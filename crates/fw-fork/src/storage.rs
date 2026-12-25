//! Multi-backend Copy-on-Write directory cloning and delta byte accounting.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use fw_protocol::{StorageBackendKind, StorageBackendPreference};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::ForkError;

/// Host-owned ZFS clone metadata persisted outside the writable fork directory
/// (at `<state_dir>/forks/<fork_id>.zfs.json` with `0o700` dir and `0o600` file).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZfsCloneMetadata {
    pub snapshot_name: String,
    pub clone_dataset: String,
}

/// Validates a ZFS dataset or snapshot identifier strictly against
/// `^[A-Za-z0-9_./@-]+$` with no leading `-`, no `..`, and no leading/trailing `/`.
pub fn validate_zfs_name(name: &str) -> Result<(), ForkError> {
    if name.is_empty()
        || name.len() > 255
        || name.starts_with('-')
        || name.starts_with('/')
        || name.ends_with('/')
        || name.contains("..")
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b'@' | b'-'))
    {
        return Err(ForkError::BackendFailed {
            backend: "zfs".to_string(),
            reason: format!("invalid ZFS identifier `{name}`"),
        });
    }
    Ok(())
}

/// Validates a ZFS clone dataset name (must satisfy [`validate_zfs_name`] and contain no `@`).
pub fn validate_zfs_clone_dataset(dataset: &str) -> Result<(), ForkError> {
    validate_zfs_name(dataset)?;
    if dataset.contains('@') {
        return Err(ForkError::BackendFailed {
            backend: "zfs".to_string(),
            reason: format!("ZFS clone dataset `{dataset}` must not contain `@`"),
        });
    }
    Ok(())
}

/// Validates a ZFS snapshot name (must satisfy [`validate_zfs_name`] and have exact `dataset@snap` form).
pub fn validate_zfs_snapshot_name(snapshot: &str) -> Result<(), ForkError> {
    validate_zfs_name(snapshot)?;
    let Some((ds, snap)) = snapshot.split_once('@') else {
        return Err(ForkError::BackendFailed {
            backend: "zfs".to_string(),
            reason: format!("ZFS snapshot `{snapshot}` must be in `dataset@snapshot` form"),
        });
    };
    if ds.is_empty() || snap.is_empty() || snap.contains('@') || snap.contains('/') {
        return Err(ForkError::BackendFailed {
            backend: "zfs".to_string(),
            reason: format!("invalid ZFS snapshot `{snapshot}`"),
        });
    }
    Ok(())
}

/// Computes a host-owned fallback ZFS metadata path outside the writable fork directory
/// when callers invoke [`clone_directory_cow`] directly without a [`crate::ForkManager`] state dir.
pub fn default_host_zfs_meta_path(fork_dir: &Path) -> PathBuf {
    let canonical_or_raw = fs::canonicalize(fork_dir).unwrap_or_else(|_| fork_dir.to_path_buf());
    let mut hasher = Sha256::new();
    hasher.update(canonical_or_raw.to_string_lossy().as_bytes());
    let digest = hex::encode(hasher.finalize());
    let uid = current_host_uid();
    std::env::temp_dir()
        .join(format!("forgeway-zfs-state-{uid}"))
        .join(format!("{}.zfs.json", &digest[..32]))
}

fn current_host_uid() -> u32 {
    #[cfg(unix)]
    {
        // SAFETY: `geteuid` is an async-signal-safe POSIX getter with no preconditions.
        unsafe { libc::geteuid() }
    }
    #[cfg(not(unix))]
    {
        0
    }
}

/// Atomically writes `content` to a host-owned private file (`0o700` parent dir, `0o600` file).
pub(crate) fn write_host_private_file(path: &Path, content: &[u8]) -> Result<(), ForkError> {
    let parent = path.parent().ok_or_else(|| {
        ForkError::InvalidTargetDir(
            path.display().to_string(),
            "host metadata file path has no parent directory".to_string(),
        )
    })?;
    fs::create_dir_all(parent).map_err(|e| ForkError::io_at(parent, e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))
            .map_err(|e| ForkError::io_at(parent, e))?;
    }

    let seq = TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("payload");
    let tmp_path = parent.join(format!(
        ".fw_priv_tmp_{}_{}_{}",
        std::process::id(),
        seq,
        file_name
    ));

    let write_res = (|| -> Result<(), std::io::Error> {
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&tmp_path)?;
        file.write_all(content)?;
        file.flush()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))?;
        }
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(ForkError::io_at(path, err));
    }
    Ok(())
}

static TMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

#[cfg(unix)]
type InodeKey = (u64, u64);

/// Clones `source` into `target` using the requested Copy-on-Write backend (or
/// auto-detecting native OS CoW support with graceful portable fallback).
///
/// Returns `(backend_used, logical_bytes, physical_delta_bytes)`.
pub fn clone_directory_cow(
    source: &Path,
    target: &Path,
    preference: StorageBackendPreference,
) -> Result<(StorageBackendKind, u64, u64), ForkError> {
    clone_directory_cow_with_zfs_meta(source, target, preference, None)
}

/// Clones `source` into `target` using the requested Copy-on-Write backend, persisting
/// any ZFS clone metadata into host-owned `zfs_meta_path` (never inside writable `target`).
pub fn clone_directory_cow_with_zfs_meta(
    source: &Path,
    target: &Path,
    preference: StorageBackendPreference,
    zfs_meta_path: Option<&Path>,
) -> Result<(StorageBackendKind, u64, u64), ForkError> {
    let clean_source = normalize_trailing_slash(source);
    let clean_target = normalize_trailing_slash(target);

    if !clean_source.exists() || !clean_source.is_dir() {
        return Err(ForkError::InvalidSourceDir(
            clean_source.display().to_string(),
        ));
    }

    validate_target_not_inside_source(&clean_source, &clean_target)?;
    prepare_clean_target_slot(&clean_target)?;

    match preference {
        StorageBackendPreference::Apfs => {
            try_apfs_clone(&clean_source, &clean_target).map_err(|reason| {
                cleanup_partial_target(&clean_target);
                ForkError::BackendFailed {
                    backend: "apfs".to_string(),
                    reason,
                }
            })?;
            let logical = compute_logical_bytes(&clean_target)?;
            Ok((StorageBackendKind::ApfsClone, logical, 0))
        }
        StorageBackendPreference::Btrfs => {
            try_btrfs_snapshot(&clean_source, &clean_target).map_err(|reason| {
                cleanup_partial_target(&clean_target);
                ForkError::BackendFailed {
                    backend: "btrfs".to_string(),
                    reason,
                }
            })?;
            let logical = compute_logical_bytes(&clean_target)?;
            Ok((StorageBackendKind::Btrfs, logical, 0))
        }
        StorageBackendPreference::Zfs => {
            try_zfs_clone(&clean_source, &clean_target, zfs_meta_path).map_err(|reason| {
                cleanup_partial_target(&clean_target);
                ForkError::BackendFailed {
                    backend: "zfs".to_string(),
                    reason,
                }
            })?;
            let logical = compute_logical_bytes(&clean_target)?;
            Ok((StorageBackendKind::Zfs, logical, 0))
        }
        StorageBackendPreference::XfsReflink => {
            try_xfs_reflink(&clean_source, &clean_target).map_err(|reason| {
                cleanup_partial_target(&clean_target);
                ForkError::BackendFailed {
                    backend: "xfs_reflink".to_string(),
                    reason,
                }
            })?;
            let logical = compute_logical_bytes(&clean_target)?;
            Ok((StorageBackendKind::XfsReflink, logical, 0))
        }
        StorageBackendPreference::Copy => {
            let (logical, physical) = hardlink_or_copy_tree(&clean_source, &clean_target, false)?;
            Ok((StorageBackendKind::HardlinkCopy, logical, physical))
        }
        StorageBackendPreference::Auto => clone_auto(&clean_source, &clean_target, zfs_meta_path),
    }
}

/// Computes `(logical_bytes, modified_or_unique_bytes)` of `fork` compared
/// against `parent`.
///
/// Files that share Unix `(dev, ino)` with `parent` or remain byte-identical at
/// the same relative path (as produced by APFS `clonefile`, Btrfs/ZFS
/// snapshots, or XFS reflinks prior to mutation) contribute `0` toward
/// `modified_or_unique_bytes`. Modified or newly created files contribute their
/// full `metadata.len()`.
pub fn compute_delta_bytes_against_parent(
    parent: &Path,
    fork: &Path,
) -> Result<(u64, u64), ForkError> {
    if !parent.exists() || !parent.is_dir() {
        return Err(ForkError::InvalidSourceDir(parent.display().to_string()));
    }
    if !fork.exists() || !fork.is_dir() {
        return Err(ForkError::InvalidTargetDir(
            fork.display().to_string(),
            "fork directory does not exist".to_string(),
        ));
    }

    #[cfg(unix)]
    let parent_inodes = collect_regular_inodes(parent)?;

    let mut logical_bytes = 0u64;
    let mut delta_bytes = 0u64;
    walk_delta_recursive(
        parent,
        fork,
        fork,
        #[cfg(unix)]
        &parent_inodes,
        &mut logical_bytes,
        &mut delta_bytes,
    )?;

    Ok((logical_bytes, delta_bytes))
}

/// Atomically writes `content` to `path` via a sibling temporary file + rename.
///
/// Crucially, this replaces the directory entry with a fresh inode instead of
/// truncating in place, ensuring hardlinks (`HardlinkCopy`) and CoW extents
/// shared with a golden parent are never mutated in the parent directory.
pub(crate) fn write_file_cow_safe(path: &Path, content: &[u8]) -> Result<(), ForkError> {
    let parent = path.parent().ok_or_else(|| {
        ForkError::InvalidTargetDir(
            path.display().to_string(),
            "file path has no parent directory".to_string(),
        )
    })?;
    fs::create_dir_all(parent).map_err(|e| ForkError::io_at(parent, e))?;

    let existing_perms = match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => Some(meta.permissions()),
        _ => None,
    };

    let seq = TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("payload");
    let tmp_name = format!(".fw_cow_tmp_{}_{}_{}", std::process::id(), seq, file_name);
    let tmp_path = parent.join(tmp_name);

    let write_res = (|| -> Result<(), std::io::Error> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        file.write_all(content)?;
        file.flush()?;
        if let Some(perms) = existing_perms {
            fs::set_permissions(&tmp_path, perms)?;
        }
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(ForkError::io_at(path, err));
    }

    Ok(())
}

fn clone_auto(
    source: &Path,
    target: &Path,
    zfs_meta_path: Option<&Path>,
) -> Result<(StorageBackendKind, u64, u64), ForkError> {
    let mut attempts: Vec<String> = Vec::new();
    if cfg!(target_os = "macos") {
        match try_apfs_clone(source, target) {
            Ok(()) => {
                let (logical, delta) = measure_cow_storage_bytes_with_zfs_meta(
                    source,
                    target,
                    StorageBackendKind::ApfsClone,
                    zfs_meta_path,
                )?;
                return Ok((StorageBackendKind::ApfsClone, logical, delta));
            }
            Err(e) => {
                attempts.push(format!("apfs: {e}"));
                cleanup_partial_target(target);
            }
        }

        match try_zfs_clone(source, target, zfs_meta_path) {
            Ok(()) => {
                let (logical, delta) = measure_cow_storage_bytes_with_zfs_meta(
                    source,
                    target,
                    StorageBackendKind::Zfs,
                    zfs_meta_path,
                )?;
                return Ok((StorageBackendKind::Zfs, logical, delta));
            }
            Err(e) => {
                attempts.push(format!("zfs: {e}"));
                cleanup_partial_target(target);
            }
        }
    } else {
        match try_btrfs_snapshot(source, target) {
            Ok(()) => {
                let (logical, delta) = measure_cow_storage_bytes_with_zfs_meta(
                    source,
                    target,
                    StorageBackendKind::Btrfs,
                    zfs_meta_path,
                )?;
                return Ok((StorageBackendKind::Btrfs, logical, delta));
            }
            Err(e) => {
                attempts.push(format!("btrfs: {e}"));
                cleanup_partial_target(target);
            }
        }

        match try_zfs_clone(source, target, zfs_meta_path) {
            Ok(()) => {
                let (logical, delta) = measure_cow_storage_bytes_with_zfs_meta(
                    source,
                    target,
                    StorageBackendKind::Zfs,
                    zfs_meta_path,
                )?;
                return Ok((StorageBackendKind::Zfs, logical, delta));
            }
            Err(e) => {
                attempts.push(format!("zfs: {e}"));
                cleanup_partial_target(target);
            }
        }

        match try_xfs_reflink(source, target) {
            Ok(()) => {
                let (logical, delta) = measure_cow_storage_bytes_with_zfs_meta(
                    source,
                    target,
                    StorageBackendKind::XfsReflink,
                    zfs_meta_path,
                )?;
                return Ok((StorageBackendKind::XfsReflink, logical, delta));
            }
            Err(e) => {
                attempts.push(format!("reflink: {e}"));
                cleanup_partial_target(target);
            }
        }
    }

    let src_fs = detect_filesystem_type(source).unwrap_or_else(|| "unknown".to_string());
    let target_parent = target.parent().unwrap_or(target);
    let dst_fs = detect_filesystem_type(target_parent).unwrap_or_else(|| "unknown".to_string());
    let required = if cfg!(target_os = "macos") {
        "APFS or ZFS on the same volume"
    } else {
        "Btrfs, ZFS, or XFS (reflink=1) on the same filesystem mount"
    };
    Err(ForkError::BackendFailed {
        backend: "auto".to_string(),
        reason: format!(
            "no Copy-on-Write filesystem backend succeeded (source fs=`{src_fs}`, target fs=`{dst_fs}`); requires {required}. Silent full copy/hardlink fallback is disabled. Attempts: {}",
            attempts.join("; ")
        ),
    })
}

/// Detects the underlying filesystem type (e.g. `btrfs`, `xfs`, `ext4`, `zfs`, `apfs`) for `path`.
pub fn detect_filesystem_type(path: &Path) -> Option<String> {
    let probe = if path.exists() {
        fs::canonicalize(path)
            .ok()
            .unwrap_or_else(|| path.to_path_buf())
    } else {
        path.parent()
            .and_then(|p| fs::canonicalize(p).ok())
            .unwrap_or_else(|| path.to_path_buf())
    };

    #[cfg(target_os = "linux")]
    {
        if let Ok(out) = Command::new("stat")
            .args(["-f", "-c", "%T"])
            .arg(&probe)
            .output()
        {
            if out.status.success() {
                let fs_name = String::from_utf8_lossy(&out.stdout)
                    .trim()
                    .to_ascii_lowercase();
                if !fs_name.is_empty() {
                    if fs_name == "ext2/ext3" {
                        return Some("ext4".to_string());
                    }
                    return Some(fs_name);
                }
            }
        }
        if let Ok(mounts) = fs::read_to_string("/proc/mounts") {
            let probe_str = probe.to_string_lossy();
            let mut best: Option<(usize, String)> = None;
            for line in mounts.lines() {
                let mut parts = line.split_whitespace();
                let _dev = parts.next();
                let mnt = match parts.next() {
                    Some(m) => m,
                    None => continue,
                };
                let fstype = match parts.next() {
                    Some(t) => t,
                    None => continue,
                };
                if probe_str.starts_with(mnt)
                    && (mnt == "/"
                        || probe_str.len() == mnt.len()
                        || probe_str.as_bytes().get(mnt.len()) == Some(&b'/'))
                    && best.as_ref().is_none_or(|(len, _)| mnt.len() > *len)
                {
                    best = Some((mnt.len(), fstype.to_ascii_lowercase()));
                }
            }
            return best.map(|(_, t)| t);
        }
        None
    }

    #[cfg(target_os = "macos")]
    {
        use std::ffi::{CStr, CString};
        use std::os::unix::ffi::OsStrExt;
        if let Ok(c_path) = CString::new(probe.as_os_str().as_bytes()) {
            let mut st: libc::statfs = unsafe { std::mem::zeroed() };
            // SAFETY: `c_path` is a valid NUL-terminated path and `st` is valid writable memory.
            if unsafe { libc::statfs(c_path.as_ptr(), &mut st) } == 0 {
                // SAFETY: `statfs` populates `f_fstypename` as a NUL-terminated ASCII string.
                let fs_name = unsafe { CStr::from_ptr(st.f_fstypename.as_ptr()) }
                    .to_string_lossy()
                    .trim()
                    .to_ascii_lowercase();
                if !fs_name.is_empty() {
                    return Some(fs_name);
                }
            }
        }
        None
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = probe;
        None
    }
}

/// Measures `(logical_bytes, physical_delta_bytes)` for a fork without reading
/// unchanged multi-hundred-MB Copy-on-Write files twice.
pub fn measure_cow_storage_bytes(
    source: &Path,
    fork: &Path,
    backend: StorageBackendKind,
) -> Result<(u64, u64), ForkError> {
    measure_cow_storage_bytes_with_zfs_meta(source, fork, backend, None)
}

/// Measures `(logical_bytes, physical_delta_bytes)` for a fork using an optional host-owned
/// `zfs_meta_path` for ZFS `used` queries.
pub fn measure_cow_storage_bytes_with_zfs_meta(
    source: &Path,
    fork: &Path,
    backend: StorageBackendKind,
    zfs_meta_path: Option<&Path>,
) -> Result<(u64, u64), ForkError> {
    let logical = compute_logical_bytes_best_effort(fork)?;
    match backend {
        StorageBackendKind::Btrfs => {
            if let Some(excl) = query_btrfs_exclusive_bytes(fork) {
                return Ok((logical, excl));
            }
            Ok((logical, 0))
        }
        StorageBackendKind::Zfs => {
            if let Some(used) = query_zfs_used_bytes(fork, zfs_meta_path) {
                return Ok((logical, used));
            }
            Ok((logical, 0))
        }
        StorageBackendKind::ApfsClone | StorageBackendKind::XfsReflink => {
            if logical <= 32 * 1024 * 1024 {
                if let Ok((l, d)) = compute_delta_bytes_against_parent(source, fork) {
                    return Ok((l, d));
                }
            }
            Ok((logical, 0))
        }
        StorageBackendKind::HardlinkCopy => Ok((logical, logical)),
    }
}

/// Removes a fork's storage tree using the backend-appropriate teardown
/// (`btrfs subvolume delete`, `zfs destroy`, or `remove_dir_all`).
pub fn remove_fork_storage(fork_dir: &Path, backend: StorageBackendKind) -> Result<(), ForkError> {
    remove_fork_storage_with_zfs_meta(fork_dir, backend, None)
}

/// Removes a fork's storage tree, reading ZFS clone metadata strictly from host-owned
/// `zfs_meta_path` (never from writable `fork_dir/.forgeway/`).
pub fn remove_fork_storage_with_zfs_meta(
    fork_dir: &Path,
    backend: StorageBackendKind,
    zfs_meta_path: Option<&Path>,
) -> Result<(), ForkError> {
    if !fork_dir.exists() && fs::symlink_metadata(fork_dir).is_err() {
        if backend == StorageBackendKind::Zfs {
            let meta_path = zfs_meta_path
                .map(Path::to_path_buf)
                .unwrap_or_else(|| default_host_zfs_meta_path(fork_dir));
            destroy_zfs_from_host_meta(&meta_path)?;
        }
        return Ok(());
    }

    if backend == StorageBackendKind::Zfs {
        let meta_path = zfs_meta_path
            .map(Path::to_path_buf)
            .unwrap_or_else(|| default_host_zfs_meta_path(fork_dir));
        destroy_zfs_from_host_meta(&meta_path)?;
        if fork_dir.exists() {
            let fallback_meta = default_host_zfs_meta_path(fork_dir);
            if fallback_meta != meta_path {
                destroy_zfs_from_host_meta(&fallback_meta)?;
            }
        }
        if !fork_dir.exists() {
            return Ok(());
        }
    }

    if backend == StorageBackendKind::Btrfs {
        let deleted_direct = Command::new("btrfs")
            .args(["subvolume", "delete"])
            .arg(fork_dir)
            .output()
            .is_ok_and(|out| out.status.success() && !fork_dir.exists());
        if deleted_direct {
            return Ok(());
        }
        #[cfg(target_os = "linux")]
        {
            let deleted_sudo = crate::isolation::privileged_command("btrfs")
                .args(["subvolume", "delete"])
                .arg(fork_dir)
                .output()
                .is_ok_and(|out| out.status.success() && !fork_dir.exists());
            if deleted_sudo {
                return Ok(());
            }
        }
    }

    match fs::remove_dir_all(fork_dir) {
        Ok(()) => Ok(()),
        Err(err) => {
            #[cfg(target_os = "linux")]
            {
                let rm_ok = crate::isolation::privileged_command("rm")
                    .args(["-rf", "--"])
                    .arg(fork_dir)
                    .output()
                    .is_ok_and(|out| out.status.success() && !fork_dir.exists());
                if rm_ok {
                    return Ok(());
                }
            }
            Err(ForkError::io_at(fork_dir, err))
        }
    }
}

fn load_validated_zfs_meta(meta_path: &Path) -> Result<Option<ZfsCloneMetadata>, ForkError> {
    let raw = match fs::read_to_string(meta_path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(ForkError::io_at(meta_path, e)),
    };
    let meta: ZfsCloneMetadata = serde_json::from_str(&raw)?;
    validate_zfs_clone_dataset(&meta.clone_dataset)?;
    validate_zfs_snapshot_name(&meta.snapshot_name)?;
    Ok(Some(meta))
}

fn destroy_zfs_from_host_meta(meta_path: &Path) -> Result<(), ForkError> {
    let Some(meta) = load_validated_zfs_meta(meta_path)? else {
        return Ok(());
    };
    let _ = Command::new("zfs")
        .args(["destroy", "-f", &meta.clone_dataset])
        .output();
    let _ = Command::new("zfs")
        .args(["destroy", &meta.snapshot_name])
        .output();
    let _ = fs::remove_file(meta_path);
    Ok(())
}

fn query_btrfs_exclusive_bytes(fork: &Path) -> Option<u64> {
    let parse_excl = |stdout: &[u8]| -> Option<u64> {
        let text = String::from_utf8_lossy(stdout);
        for line in text.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() >= 2 {
                if let Ok(excl) = cols[1].parse::<u64>() {
                    return Some(excl);
                }
            }
        }
        None
    };

    if let Ok(out) = Command::new("btrfs")
        .args(["filesystem", "du", "-s", "--raw"])
        .arg(fork)
        .output()
    {
        if out.status.success() {
            if let Some(v) = parse_excl(&out.stdout) {
                return Some(v);
            }
        }
    }
    #[cfg(target_os = "linux")]
    if let Ok(out) = crate::isolation::privileged_command("btrfs")
        .args(["filesystem", "du", "-s", "--raw"])
        .arg(fork)
        .output()
    {
        if out.status.success() {
            if let Some(v) = parse_excl(&out.stdout) {
                return Some(v);
            }
        }
    }
    None
}

fn query_zfs_used_bytes(fork: &Path, zfs_meta_path: Option<&Path>) -> Option<u64> {
    let meta_path = zfs_meta_path
        .map(Path::to_path_buf)
        .unwrap_or_else(|| default_host_zfs_meta_path(fork));
    let meta = load_validated_zfs_meta(&meta_path).ok()??;
    let out = Command::new("zfs")
        .args(["get", "-Hp", "-o", "value", "used", &meta.clone_dataset])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<u64>()
        .ok()
}

fn compute_logical_bytes_best_effort(root: &Path) -> Result<u64, ForkError> {
    #[cfg(target_os = "linux")]
    {
        match compute_logical_bytes(root) {
            Ok(n) => Ok(n),
            Err(err) => {
                if let Ok(out) = crate::isolation::privileged_command("du")
                    .args(["-sb"])
                    .arg(root)
                    .output()
                {
                    if out.status.success() {
                        if let Some(tok) = String::from_utf8_lossy(&out.stdout)
                            .split_whitespace()
                            .next()
                        {
                            if let Ok(bytes) = tok.parse::<u64>() {
                                return Ok(bytes);
                            }
                        }
                    }
                }
                Err(err)
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        compute_logical_bytes(root)
    }
}

fn try_apfs_clone(source: &Path, target: &Path) -> Result<(), String> {
    let cp_bin = if Path::new("/bin/cp").exists() {
        "/bin/cp"
    } else {
        "cp"
    };
    let output = Command::new(cp_bin)
        .arg("-cR")
        .arg(source)
        .arg(target)
        .output()
        .map_err(|e| format!("failed to spawn `{cp_bin} -cR`: {e}"))?;

    if output.status.success() && target.is_dir() {
        Ok(())
    } else {
        Err(command_failure_message(
            "cp -cR",
            &output.stderr,
            output.status.code(),
        ))
    }
}

fn try_btrfs_snapshot(source: &Path, target: &Path) -> Result<(), String> {
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut output = Command::new("btrfs")
        .args(["subvolume", "snapshot"])
        .arg(source)
        .arg(target)
        .output()
        .map_err(|e| format!("failed to spawn `btrfs subvolume snapshot`: {e}"))?;

    #[cfg(target_os = "linux")]
    if !output.status.success() {
        if let Ok(sudo_out) = crate::isolation::privileged_command("btrfs")
            .args(["subvolume", "snapshot"])
            .arg(source)
            .arg(target)
            .output()
        {
            if sudo_out.status.success() {
                output = sudo_out;
            }
        }
    }

    if !output.status.success() || !target.is_dir() {
        return Err(command_failure_message(
            "btrfs subvolume snapshot",
            &output.stderr,
            output.status.code(),
        ));
    }

    // Best-effort sync on the parent subvolume when permitted by privileges.
    let _ = Command::new("btrfs")
        .args(["subvolume", "sync"])
        .arg(source)
        .output();

    Ok(())
}

fn try_zfs_clone(source: &Path, target: &Path, zfs_meta_path: Option<&Path>) -> Result<(), String> {
    let source_canon = fs::canonicalize(source).map_err(|e| {
        format!(
            "failed to canonicalize ZFS source `{}`: {e}",
            source.display()
        )
    })?;

    let list_out = Command::new("zfs")
        .args(["list", "-H", "-o", "name,mountpoint"])
        .arg(&source_canon)
        .output()
        .map_err(|e| format!("failed to spawn `zfs list`: {e}"))?;

    if !list_out.status.success() {
        return Err(command_failure_message(
            "zfs list",
            &list_out.stderr,
            list_out.status.code(),
        ));
    }

    let stdout = String::from_utf8_lossy(&list_out.stdout);
    let line = stdout
        .lines()
        .next()
        .ok_or_else(|| "empty output from `zfs list`".to_string())?;
    let (dataset, mountpoint) = line
        .split_once('\t')
        .ok_or_else(|| format!("unexpected `zfs list` output: {line}"))?;
    let dataset = dataset.trim();

    if Path::new(mountpoint.trim()) != source_canon {
        return Err(format!(
            "source `{}` is not the root mountpoint of dataset `{dataset}` (`{mountpoint}`)",
            source_canon.display()
        ));
    }

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tag = format!("fw_{}_{}_{}", std::process::id(), nanos, seq);
    let snapshot_name = format!("{dataset}@{tag}");
    let parent_pool = dataset.split('/').next().unwrap_or(dataset);
    let clone_dataset = format!("{parent_pool}/{tag}");

    validate_zfs_snapshot_name(&snapshot_name).map_err(|e| e.to_string())?;
    validate_zfs_clone_dataset(&clone_dataset).map_err(|e| e.to_string())?;

    let snap_out = Command::new("zfs")
        .arg("snapshot")
        .arg(&snapshot_name)
        .output()
        .map_err(|e| format!("failed to spawn `zfs snapshot`: {e}"))?;

    if !snap_out.status.success() {
        return Err(command_failure_message(
            "zfs snapshot",
            &snap_out.stderr,
            snap_out.status.code(),
        ));
    }

    let cleanup_zfs = |destroy_clone: bool| {
        if destroy_clone {
            let _ = Command::new("zfs")
                .args(["destroy", "-f", &clone_dataset])
                .output();
        }
        let _ = Command::new("zfs")
            .args(["destroy", &snapshot_name])
            .output();
    };

    let mount_opt = format!("mountpoint={}", target.display());
    let clone_out = Command::new("zfs")
        .args(["clone", "-o"])
        .arg(&mount_opt)
        .arg(&snapshot_name)
        .arg(&clone_dataset)
        .output();

    match clone_out {
        Ok(out) if out.status.success() && target.is_dir() => {
            let meta_path = zfs_meta_path
                .map(Path::to_path_buf)
                .unwrap_or_else(|| default_host_zfs_meta_path(target));
            let meta = ZfsCloneMetadata {
                snapshot_name: snapshot_name.clone(),
                clone_dataset: clone_dataset.clone(),
            };
            let encoded = serde_json::to_vec_pretty(&meta).map_err(|e| {
                cleanup_zfs(true);
                format!("failed to serialize ZFS clone metadata: {e}")
            })?;
            write_host_private_file(&meta_path, &encoded).map_err(|e| {
                cleanup_zfs(true);
                format!(
                    "failed to persist host ZFS metadata `{}`: {e}",
                    meta_path.display()
                )
            })?;
            Ok(())
        }
        Ok(out) => {
            // Destroy clone first (it may have been created even if the mount check failed),
            // then destroy the snapshot.
            cleanup_zfs(true);
            if out.status.success() {
                Err(format!(
                    "`zfs clone` succeeded but target mountpoint `{}` is not a mounted directory",
                    target.display()
                ))
            } else {
                Err(command_failure_message(
                    "zfs clone",
                    &out.stderr,
                    out.status.code(),
                ))
            }
        }
        Err(err) => {
            cleanup_zfs(false);
            Err(format!("failed to spawn `zfs clone`: {err}"))
        }
    }
}

fn try_xfs_reflink(source: &Path, target: &Path) -> Result<(), String> {
    let output = Command::new("cp")
        .args(["--reflink=always", "-a"])
        .arg(source)
        .arg(target)
        .output()
        .map_err(|e| format!("failed to spawn `cp --reflink=always -a`: {e}"))?;

    if output.status.success() && target.is_dir() {
        Ok(())
    } else {
        Err(command_failure_message(
            "cp --reflink=always -a",
            &output.stderr,
            output.status.code(),
        ))
    }
}

fn hardlink_or_copy_tree(
    source: &Path,
    target: &Path,
    allow_hardlink: bool,
) -> Result<(u64, u64), ForkError> {
    #[cfg(unix)]
    let source_inodes = collect_regular_inodes(source)?;

    fs::create_dir_all(target).map_err(|e| ForkError::io_at(target, e))?;

    let mut logical_bytes = 0u64;
    let mut physical_delta_bytes = 0u64;

    if let Err(err) = copy_dir_recursive(
        source,
        target,
        allow_hardlink,
        #[cfg(unix)]
        &source_inodes,
        &mut logical_bytes,
        &mut physical_delta_bytes,
    ) {
        cleanup_partial_target(target);
        return Err(err);
    }

    Ok((logical_bytes, physical_delta_bytes))
}

fn copy_dir_recursive(
    src_dir: &Path,
    dst_dir: &Path,
    allow_hardlink: bool,
    #[cfg(unix)] source_inodes: &HashSet<InodeKey>,
    logical_bytes: &mut u64,
    physical_delta_bytes: &mut u64,
) -> Result<(), ForkError> {
    let mut entries: Vec<_> = fs::read_dir(src_dir)
        .map_err(|e| ForkError::io_at(src_dir, e))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| ForkError::io_at(src_dir, e))?;
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let src_path = entry.path();
        let dst_path = dst_dir.join(entry.file_name());
        let meta = fs::symlink_metadata(&src_path).map_err(|e| ForkError::io_at(&src_path, e))?;
        let file_type = meta.file_type();

        if file_type.is_dir() {
            fs::create_dir_all(&dst_path).map_err(|e| ForkError::io_at(&dst_path, e))?;
            copy_dir_recursive(
                &src_path,
                &dst_path,
                allow_hardlink,
                #[cfg(unix)]
                source_inodes,
                logical_bytes,
                physical_delta_bytes,
            )?;
            let _ = fs::set_permissions(&dst_path, meta.permissions());
        } else if file_type.is_symlink() {
            let link_target =
                fs::read_link(&src_path).map_err(|e| ForkError::io_at(&src_path, e))?;
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(&link_target, &dst_path)
                    .map_err(|e| ForkError::io_at(&dst_path, e))?;
            }
            #[cfg(not(unix))]
            {
                let _ = link_target;
                fs::copy(&src_path, &dst_path).map_err(|e| ForkError::io_at(&dst_path, e))?;
            }
        } else if file_type.is_file() {
            if !allow_hardlink || fs::hard_link(&src_path, &dst_path).is_err() {
                fs::copy(&src_path, &dst_path).map_err(|e| ForkError::io_at(&dst_path, e))?;
            }

            let dst_meta =
                fs::symlink_metadata(&dst_path).map_err(|e| ForkError::io_at(&dst_path, e))?;
            let len = dst_meta.len();
            *logical_bytes += len;

            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if !source_inodes.contains(&(dst_meta.dev(), dst_meta.ino())) {
                    *physical_delta_bytes += len;
                }
            }
            #[cfg(not(unix))]
            {
                if !allow_hardlink {
                    *physical_delta_bytes += len;
                }
            }
        }
        // Ignore special runtime files such as FIFOs or Unix domain sockets during portable tree walk.
    }

    Ok(())
}

fn compute_logical_bytes(root: &Path) -> Result<u64, ForkError> {
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = fs::read_dir(&dir).map_err(|e| ForkError::io_at(&dir, e))?;
        for entry in entries {
            let entry = entry.map_err(|e| ForkError::io_at(&dir, e))?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).map_err(|e| ForkError::io_at(&path, e))?;
            if meta.file_type().is_dir() {
                stack.push(path);
            } else if meta.file_type().is_file() {
                total += meta.len();
            }
        }
    }
    Ok(total)
}

#[cfg(unix)]
fn collect_regular_inodes(root: &Path) -> Result<HashSet<InodeKey>, ForkError> {
    use std::os::unix::fs::MetadataExt;

    let mut inodes = HashSet::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = fs::read_dir(&dir).map_err(|e| ForkError::io_at(&dir, e))?;
        for entry in entries {
            let entry = entry.map_err(|e| ForkError::io_at(&dir, e))?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).map_err(|e| ForkError::io_at(&path, e))?;
            if meta.file_type().is_dir() {
                stack.push(path);
            } else if meta.file_type().is_file() {
                inodes.insert((meta.dev(), meta.ino()));
            }
        }
    }
    Ok(inodes)
}

fn walk_delta_recursive(
    parent_root: &Path,
    fork_root: &Path,
    current_dir: &Path,
    #[cfg(unix)] parent_inodes: &HashSet<InodeKey>,
    logical_bytes: &mut u64,
    delta_bytes: &mut u64,
) -> Result<(), ForkError> {
    let entries = fs::read_dir(current_dir).map_err(|e| ForkError::io_at(current_dir, e))?;
    for entry in entries {
        let entry = entry.map_err(|e| ForkError::io_at(current_dir, e))?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| ForkError::io_at(&path, e))?;
        let file_type = meta.file_type();

        if file_type.is_dir() {
            walk_delta_recursive(
                parent_root,
                fork_root,
                &path,
                #[cfg(unix)]
                parent_inodes,
                logical_bytes,
                delta_bytes,
            )?;
        } else if file_type.is_file() {
            let len = meta.len();
            *logical_bytes += len;

            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if parent_inodes.contains(&(meta.dev(), meta.ino())) {
                    continue;
                }
            }

            let rel = path.strip_prefix(fork_root).unwrap_or(&path);
            let candidate_parent = parent_root.join(rel);
            let is_unmodified = match fs::symlink_metadata(&candidate_parent) {
                Ok(p_meta) if p_meta.file_type().is_file() && p_meta.len() == len => {
                    files_are_identical(&candidate_parent, &path)?
                }
                _ => false,
            };

            if !is_unmodified {
                *delta_bytes += len;
            }
        }
    }
    Ok(())
}

fn files_are_identical(a: &Path, b: &Path) -> Result<bool, ForkError> {
    let mut fa = File::open(a).map_err(|e| ForkError::io_at(a, e))?;
    let mut fb = File::open(b).map_err(|e| ForkError::io_at(b, e))?;
    let mut buf_a = [0u8; 64 * 1024];
    let mut buf_b = [0u8; 64 * 1024];

    loop {
        let read_a = read_chunk(&mut fa, &mut buf_a).map_err(|e| ForkError::io_at(a, e))?;
        let read_b = read_chunk(&mut fb, &mut buf_b).map_err(|e| ForkError::io_at(b, e))?;
        if read_a != read_b {
            return Ok(false);
        }
        if read_a == 0 {
            return Ok(true);
        }
        if buf_a[..read_a] != buf_b[..read_b] {
            return Ok(false);
        }
    }
}

fn read_chunk(file: &mut File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0usize;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

fn normalize_trailing_slash(path: &Path) -> PathBuf {
    if path.as_os_str().is_empty() {
        PathBuf::new()
    } else {
        path.components().collect()
    }
}

fn validate_target_not_inside_source(source: &Path, target: &Path) -> Result<(), ForkError> {
    use std::path::Component;

    if target.as_os_str().is_empty() {
        return Err(ForkError::InvalidTargetDir(
            target.display().to_string(),
            "target path must not be empty".to_string(),
        ));
    }

    let src_canon = fs::canonicalize(source).map_err(|e| ForkError::io_at(source, e))?;

    let abs_target = if target.is_absolute() {
        target.to_path_buf()
    } else {
        std::env::current_dir()?.join(target)
    };

    // Lexically normalize `.` and `..` first so non-existent `a/../source/sub` cannot hide `..`.
    let mut normalized = PathBuf::new();
    for comp in abs_target.components() {
        match comp {
            Component::Prefix(p) => normalized.push(p.as_os_str()),
            Component::RootDir => normalized.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Normal(part) => normalized.push(part),
        }
    }

    // Canonicalize the deepest existing ancestor of the normalized path to resolve symlinks.
    let mut probe = normalized.clone();
    let mut suffix = Vec::new();
    while !probe.exists() {
        if let Some(name) = probe.file_name() {
            suffix.push(name.to_os_string());
        }
        match probe.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => probe = parent.to_path_buf(),
            _ => break,
        }
    }

    let mut target_canon = if probe.exists() {
        fs::canonicalize(&probe).map_err(|e| ForkError::io_at(&probe, e))?
    } else {
        probe
    };
    for part in suffix.into_iter().rev() {
        target_canon.push(part);
    }

    if target_canon == src_canon || target_canon.starts_with(&src_canon) {
        return Err(ForkError::InvalidTargetDir(
            target.display().to_string(),
            format!(
                "target must not equal or reside inside source `{}`",
                source.display()
            ),
        ));
    }

    Ok(())
}

fn prepare_clean_target_slot(target: &Path) -> Result<(), ForkError> {
    if target.exists() {
        if target.is_dir() {
            let mut iter = fs::read_dir(target).map_err(|e| ForkError::io_at(target, e))?;
            if iter.next().is_none() {
                fs::remove_dir(target).map_err(|e| ForkError::io_at(target, e))?;
            } else {
                return Err(ForkError::ForkAlreadyExists(target.display().to_string()));
            }
        } else {
            return Err(ForkError::ForkAlreadyExists(target.display().to_string()));
        }
    }

    if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| ForkError::io_at(parent, e))?;
    }

    Ok(())
}

fn cleanup_partial_target(target: &Path) {
    if target.exists() {
        let _ = fs::remove_dir_all(target);
    }
}

fn command_failure_message(cmd: &str, stderr: &[u8], code: Option<i32>) -> String {
    let msg = String::from_utf8_lossy(stderr).trim().to_string();
    if msg.is_empty() {
        format!("`{cmd}` exited with status {code:?}")
    } else {
        format!("`{cmd}` exited with status {code:?}: {msg}")
    }
}
