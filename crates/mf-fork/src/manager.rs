//! Ephemeral fork lifecycle and network-sealed isolation metadata manager.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use mf_protocol::{
    now_utc_rfc3339, ForkHandle, ForkSpec, StorageBackendKind, StorageBackendPreference,
};
use serde::{Deserialize, Serialize};

use crate::live_db::mask_sqlite_databases_in_fork;
use crate::masker::ShadowMasker;
use crate::postgres::{is_pgdata_dir, prepare_postgres_fork};
use crate::storage::{
    clone_directory_cow, compute_delta_bytes_against_parent, write_file_cow_safe,
};
use crate::ForkError;

/// Sealed sandbox isolation policy persisted at `<fork_dir>/.makefast/isolation.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IsolationManifest {
    pub fork_id: String,
    pub created_at_utc: String,
    pub network_sealed: bool,
    pub loopback_only: bool,
    pub linux_namespaces: Vec<String>,
    pub virtual_time_offset_sec: i64,
    pub egress_stub_endpoint: Option<String>,
    pub db_port: Option<u16>,
}

/// Validates that `fork_id` consists solely of safe `[A-Za-z0-9._-]` characters
/// and cannot traverse parent or hidden paths.
pub fn validate_fork_id(fork_id: &str) -> Result<(), ForkError> {
    if fork_id.is_empty()
        || fork_id.len() > 128
        || fork_id == "."
        || fork_id == ".."
        || fork_id.starts_with('.')
        || fork_id.contains("..")
        || !fork_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(ForkError::InvalidForkId(fork_id.to_string()));
    }
    Ok(())
}

/// Manages creation, inspection, listing, and teardown of CoW-isolated forks.
#[derive(Debug, Clone)]
pub struct ForkManager {
    state_dir: PathBuf,
}

impl ForkManager {
    /// Initializes a `ForkManager` backed by `<state_dir>/forks/*.json`.
    pub fn new(state_dir: impl Into<PathBuf>) -> Result<Self, ForkError> {
        let state_dir = state_dir.into();
        let forks_dir = state_dir.join("forks");
        fs::create_dir_all(&forks_dir).map_err(|e| ForkError::io_at(&forks_dir, e))?;
        Ok(Self { state_dir })
    }

    /// Returns the root state directory managed by this `ForkManager`.
    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// Creates a new isolated CoW fork from `spec`, configures PostgreSQL if
    /// present, streams deterministic PII/secret masking when enabled, writes
    /// `.makefast/isolation.json`, and persists `<state_dir>/forks/<fork_id>.json`.
    pub fn create_fork(&self, spec: &ForkSpec) -> Result<ForkHandle, ForkError> {
        let started = Instant::now();
        validate_fork_id(&spec.fork_id)?;

        let meta_path = self.fork_meta_path(&spec.fork_id);
        if meta_path.exists() {
            return Err(ForkError::ForkAlreadyExists(spec.fork_id.clone()));
        }

        let source_path = Path::new(&spec.source_dir);
        if !source_path.exists() || !source_path.is_dir() {
            return Err(ForkError::InvalidSourceDir(spec.source_dir.clone()));
        }

        let target_root = Path::new(&spec.target_root);
        let fork_dir = target_root.join(&spec.fork_id);
        if fork_dir.exists() {
            return Err(ForkError::ForkAlreadyExists(fork_dir.display().to_string()));
        }

        let (backend_used, _, _) = clone_directory_cow(source_path, &fork_dir, spec.backend)?;

        let finalize_res = (|| -> Result<ForkHandle, ForkError> {
            let mf_meta_dir = fork_dir.join(".makefast");
            if let Ok(meta) = fs::symlink_metadata(&mf_meta_dir) {
                if meta.file_type().is_symlink() {
                    return Err(ForkError::InvalidSourceDir(
                        "source directory contains a symlinked `.makefast` entry".to_string(),
                    ));
                }
            }

            if let Some(port) = spec.db_port {
                if is_pgdata_dir(&fork_dir) {
                    prepare_postgres_fork(&fork_dir, &spec.fork_id, port)?;
                } else {
                    let nested_pgdata = fork_dir.join("pgdata");
                    if let Ok(pg_meta) = fs::symlink_metadata(&nested_pgdata) {
                        if pg_meta.file_type().is_symlink() {
                            return Err(ForkError::PostgresConfig {
                                path: nested_pgdata.display().to_string(),
                                reason: "refusing to prepare symlinked pgdata directory"
                                    .to_string(),
                            });
                        }
                    }
                    if is_pgdata_dir(&nested_pgdata) {
                        prepare_postgres_fork(&nested_pgdata, &spec.fork_id, port)?;
                    }
                }
            }

            let masking = if spec.mask_pii {
                let masker = ShadowMasker::new(&spec.mask_salt);
                let mut report = masker.mask_directory_in_place(&fork_dir)?;
                let sqlite_report = mask_sqlite_databases_in_fork(&fork_dir, &masker)?;
                report.files_scanned += sqlite_report.files_scanned;
                report.fields_masked += sqlite_report.fields_masked;
                report.secrets_scrubbed += sqlite_report.secrets_scrubbed;
                Some(report)
            } else {
                None
            };

            let created_at_utc = now_utc_rfc3339();
            let mut linux_namespaces = vec![
                "CLONE_NEWNET".to_string(),
                "CLONE_NEWNS".to_string(),
                "CLONE_NEWPID".to_string(),
            ];
            if spec.virtual_time_offset_sec != 0 {
                linux_namespaces.push("CLONE_NEWTIME".to_string());
            }

            let isolation = IsolationManifest {
                fork_id: spec.fork_id.clone(),
                created_at_utc: created_at_utc.clone(),
                network_sealed: true,
                loopback_only: true,
                linux_namespaces,
                virtual_time_offset_sec: spec.virtual_time_offset_sec,
                egress_stub_endpoint: spec.egress_stub_endpoint.clone(),
                db_port: spec.db_port,
            };
            let isolation_path = fork_dir.join(".makefast").join("isolation.json");
            let mut isolation_bytes = serde_json::to_vec_pretty(&isolation)?;
            isolation_bytes.push(b'\n');
            write_file_cow_safe(&isolation_path, &isolation_bytes)?;

            let (logical_bytes, computed_delta) =
                compute_delta_bytes_against_parent(source_path, &fork_dir)?;
            let physical_delta_bytes = if spec.backend == StorageBackendPreference::Copy {
                logical_bytes
            } else {
                computed_delta
            };

            let handle = ForkHandle {
                fork_id: spec.fork_id.clone(),
                created_at_utc,
                source_dir: spec.source_dir.clone(),
                fork_dir: fork_dir.to_string_lossy().into_owned(),
                backend_used,
                duration_ms: started.elapsed().as_millis() as u64,
                physical_delta_bytes,
                logical_bytes,
                db_port: spec.db_port,
                virtual_time_offset_sec: spec.virtual_time_offset_sec,
                network_sealed: true,
                egress_stub_endpoint: spec.egress_stub_endpoint.clone(),
                masking,
            };

            let mut meta_bytes = serde_json::to_vec_pretty(&handle)?;
            meta_bytes.push(b'\n');
            write_file_cow_safe(&meta_path, &meta_bytes)?;

            Ok(handle)
        })();

        if finalize_res.is_err() {
            let _ = remove_fork_tree(&fork_dir, backend_used);
            let _ = fs::remove_file(&meta_path);
        }

        finalize_res
    }

    /// Lists all persisted forks sorted deterministically by `fork_id`.
    pub fn list_forks(&self) -> Result<Vec<ForkHandle>, ForkError> {
        let forks_dir = self.forks_meta_dir();
        if !forks_dir.exists() {
            return Ok(Vec::new());
        }

        let mut handles = Vec::new();
        let entries = fs::read_dir(&forks_dir).map_err(|e| ForkError::io_at(&forks_dir, e))?;
        for entry in entries {
            let entry = entry.map_err(|e| ForkError::io_at(&forks_dir, e))?;
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name.starts_with('.') || !name.ends_with(".json") {
                continue;
            }
            let bytes = fs::read(&path).map_err(|e| ForkError::io_at(&path, e))?;
            let handle: ForkHandle = serde_json::from_slice(&bytes)?;
            handles.push(handle);
        }

        handles.sort_by(|a, b| a.fork_id.cmp(&b.fork_id));
        Ok(handles)
    }

    /// Retrieves a single `ForkHandle` by `fork_id`, or `Ok(None)` if not found.
    pub fn get_fork(&self, fork_id: &str) -> Result<Option<ForkHandle>, ForkError> {
        validate_fork_id(fork_id)?;
        let meta_path = self.fork_meta_path(fork_id);
        match fs::read(&meta_path) {
            Ok(bytes) => {
                let handle: ForkHandle = serde_json::from_slice(&bytes)?;
                Ok(Some(handle))
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(ForkError::io_at(&meta_path, err)),
        }
    }

    /// Destroys a fork's directory and state metadata, returning `Ok(true)` if
    /// the fork existed and was removed, or `Ok(false)` if it did not exist.
    pub fn destroy_fork(&self, fork_id: &str) -> Result<bool, ForkError> {
        validate_fork_id(fork_id)?;
        let meta_path = self.fork_meta_path(fork_id);
        let bytes = match fs::read(&meta_path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(err) => return Err(ForkError::io_at(&meta_path, err)),
        };

        let handle: ForkHandle = serde_json::from_slice(&bytes)?;
        let fork_dir = Path::new(&handle.fork_dir);
        if fork_dir.exists() {
            remove_fork_tree(fork_dir, handle.backend_used)?;
        }

        fs::remove_file(&meta_path).map_err(|e| ForkError::io_at(&meta_path, e))?;
        Ok(true)
    }

    fn forks_meta_dir(&self) -> PathBuf {
        self.state_dir.join("forks")
    }

    fn fork_meta_path(&self, fork_id: &str) -> PathBuf {
        self.forks_meta_dir().join(format!("{fork_id}.json"))
    }
}

fn remove_fork_tree(fork_dir: &Path, backend: StorageBackendKind) -> Result<(), ForkError> {
    if backend == StorageBackendKind::Btrfs
        && Command::new("btrfs")
            .args(["subvolume", "delete"])
            .arg(fork_dir)
            .output()
            .is_ok_and(|out| out.status.success() && !fork_dir.exists())
    {
        return Ok(());
    }
    fs::remove_dir_all(fork_dir).map_err(|e| ForkError::io_at(fork_dir, e))
}
