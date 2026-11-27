//! Multi-backend Copy-on-Write directory cloning and delta byte accounting.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use mf_protocol::{StorageBackendKind, StorageBackendPreference};

use crate::ForkError;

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
            try_zfs_clone(&clean_source, &clean_target).map_err(|reason| {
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
        StorageBackendPreference::Auto => clone_auto(&clean_source, &clean_target),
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
    let tmp_name = format!(".mf_cow_tmp_{}_{}_{}", std::process::id(), seq, file_name);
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

fn clone_auto(source: &Path, target: &Path) -> Result<(StorageBackendKind, u64, u64), ForkError> {
    if cfg!(target_os = "macos") {
        if try_apfs_clone(source, target).is_ok() {
            let logical = compute_logical_bytes(target)?;
            return Ok((StorageBackendKind::ApfsClone, logical, 0));
        }
        cleanup_partial_target(target);

        if try_zfs_clone(source, target).is_ok() {
            let logical = compute_logical_bytes(target)?;
            return Ok((StorageBackendKind::Zfs, logical, 0));
        }
        cleanup_partial_target(target);
    } else {
        if try_btrfs_snapshot(source, target).is_ok() {
            let logical = compute_logical_bytes(target)?;
            return Ok((StorageBackendKind::Btrfs, logical, 0));
        }
        cleanup_partial_target(target);

        if try_zfs_clone(source, target).is_ok() {
            let logical = compute_logical_bytes(target)?;
            return Ok((StorageBackendKind::Zfs, logical, 0));
        }
        cleanup_partial_target(target);

        if try_xfs_reflink(source, target).is_ok() {
            let logical = compute_logical_bytes(target)?;
            return Ok((StorageBackendKind::XfsReflink, logical, 0));
        }
        cleanup_partial_target(target);
    }

    let (logical, physical) = hardlink_or_copy_tree(source, target, true)?;
    Ok((StorageBackendKind::HardlinkCopy, logical, physical))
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
    let output = Command::new("btrfs")
        .args(["subvolume", "snapshot"])
        .arg(source)
        .arg(target)
        .output()
        .map_err(|e| format!("failed to spawn `btrfs subvolume snapshot`: {e}"))?;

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

fn try_zfs_clone(source: &Path, target: &Path) -> Result<(), String> {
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
    let tag = format!("mf_{}_{}_{}", std::process::id(), nanos, seq);
    let snapshot_name = format!("{dataset}@{tag}");
    let parent_pool = dataset.split('/').next().unwrap_or(dataset);
    let clone_dataset = format!("{parent_pool}/{tag}");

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

    let mount_opt = format!("mountpoint={}", target.display());
    let clone_out = Command::new("zfs")
        .args(["clone", "-o"])
        .arg(&mount_opt)
        .arg(&snapshot_name)
        .arg(&clone_dataset)
        .output();

    match clone_out {
        Ok(out) if out.status.success() && target.is_dir() => Ok(()),
        Ok(out) => {
            let _ = Command::new("zfs")
                .arg("destroy")
                .arg(&snapshot_name)
                .output();
            Err(command_failure_message(
                "zfs clone",
                &out.stderr,
                out.status.code(),
            ))
        }
        Err(err) => {
            let _ = Command::new("zfs")
                .arg("destroy")
                .arg(&snapshot_name)
                .output();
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
