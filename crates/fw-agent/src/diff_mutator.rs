//! Diff-Scoped Parallel Copy-on-Write Mutation Adequacy Engine (Plane 1I & MCP `verify_diff_mutations`).
//!
//! Traditional repository-wide mutation testing is too slow for pull-request gates because it
//! mutates thousands of untouched lines serially. Forgeway restricts mutation synthesis strictly
//! to lines added or modified in `git diff`, masks string literals and comments so syntax stays
//! clean, and executes mutants concurrently across ephemeral CoW forks inside network-denied OS
//! sandboxes (`Seatbelt` / `bubblewrap`).

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use fw_fork::{ForkCreateOptions, ForkManager};
use fw_protocol::{
    AgentSandboxBackend, DiffMutationReport, ForkSpec, MutantOutcome, ProtocolError,
    StorageBackendKind, StorageBackendPreference, VerifyDiffMutationsRequest,
};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::auto_measure::{decouple_hardlinks_in_worktree, materialize_git_ref_in_fork};
use crate::executor::run_command_in_sandbox;
use crate::quarantine::generate_csprng_nonce_hex16;

const DEFAULT_MAX_MUTANTS: usize = 12;
const DEFAULT_PARALLEL_WORKERS: usize = 4;
const DEFAULT_MIN_MUTATION_SCORE_PCT: f64 = 80.0;
const MUTANT_SANDBOX_TIMEOUT: Duration = Duration::from_secs(45);

/// Single planned single-line semantic mutation on a diff-touched source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedMutant {
    pub mutant_id: String,
    pub rel_file: String,
    /// 1-based line number in the candidate file.
    pub line_number: usize,
    pub operator: String,
    pub original_line: String,
    pub mutated_line: String,
}

/// Selects the host's native network-denied OS sandbox backend.
pub fn host_default_sandbox_backend() -> AgentSandboxBackend {
    if cfg!(target_os = "macos") {
        AgentSandboxBackend::MacosSeatbelt
    } else {
        AgentSandboxBackend::LinuxBubblewrap
    }
}

fn is_supported_mutable_source_path(rel_path: &str) -> bool {
    let norm = rel_path.replace('\\', "/");
    let lower = norm.to_ascii_lowercase();
    if lower.starts_with("tests/")
        || lower.starts_with("test/")
        || lower.contains("/tests/")
        || lower.contains("/__tests__/")
    {
        return false;
    }
    let file_name = lower.rsplit('/').next().unwrap_or(&lower);
    if file_name.starts_with("test_")
        || file_name.ends_with("_test.rs")
        || file_name.ends_with("_test.py")
        || file_name.ends_with("_test.go")
        || file_name.contains(".test.")
        || file_name.contains(".spec.")
    {
        return false;
    }
    matches!(
        Path::new(file_name).extension().and_then(|e| e.to_str()),
        Some("rs" | "py" | "ts" | "tsx" | "js" | "jsx" | "go" | "sql")
    )
}

/// Parses `git diff -U0` output and extracts 1-based candidate line numbers for every added or
/// modified line across supported non-test source files.
pub fn extract_added_line_numbers_from_unified_diff(
    diff_text: &str,
) -> BTreeMap<String, BTreeSet<usize>> {
    let mut out: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    let mut current_file: Option<String> = None;
    let mut current_new_line: usize = 0;
    let mut in_hunk = false;

    for raw_line in diff_text.lines() {
        if let Some(rest) = raw_line.strip_prefix("+++ ") {
            in_hunk = false;
            let trimmed = rest.trim();
            if trimmed == "/dev/null" {
                current_file = None;
            } else {
                let rel = trimmed.strip_prefix("b/").unwrap_or(trimmed).to_string();
                if is_supported_mutable_source_path(&rel) {
                    current_file = Some(rel);
                } else {
                    current_file = None;
                }
            }
            continue;
        }
        if raw_line.starts_with("--- ") || raw_line.starts_with("diff --git ") {
            in_hunk = false;
            continue;
        }
        if let Some(after_at) = raw_line.strip_prefix("@@ ") {
            if let Some((header, _)) = after_at.split_once(" @@") {
                if let Some(plus_part) = header.split_whitespace().find(|p| p.starts_with('+')) {
                    let nums = &plus_part[1..];
                    let (start_str, count_str) = nums.split_once(',').unwrap_or((nums, "1"));
                    let start = start_str.parse::<usize>().unwrap_or(1);
                    let count = count_str.parse::<usize>().unwrap_or(1);
                    current_new_line = start;
                    in_hunk = count > 0 || start > 0;
                    continue;
                }
            }
            in_hunk = false;
            continue;
        }

        if !in_hunk {
            continue;
        }
        let Some(ref file) = current_file else {
            continue;
        };

        if raw_line.starts_with('+') && !raw_line.starts_with("+++") {
            if current_new_line > 0 {
                out.entry(file.clone())
                    .or_default()
                    .insert(current_new_line);
            }
            current_new_line = current_new_line.saturating_add(1);
        } else if raw_line.starts_with(' ') {
            current_new_line = current_new_line.saturating_add(1);
        }
    }

    out
}

/// Replaces string literals and trailing single-line comments with ASCII spaces of identical byte
/// length so operator matching never mutates text inside strings or comments while preserving 1:1
/// byte offsets into `line`.
fn mask_strings_and_comments_preserving_offsets(line: &str, ext: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = bytes.to_vec();
    let is_rust = ext == "rs";
    let is_py = ext == "py";
    let is_sql = ext == "sql";

    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];

        // Single-line comment start
        if !is_py && !is_sql && b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            for slot in &mut out[i..] {
                *slot = b' ';
            }
            break;
        }
        if is_py && b == b'#' {
            for slot in &mut out[i..] {
                *slot = b' ';
            }
            break;
        }
        if is_sql && b == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            for slot in &mut out[i..] {
                *slot = b' ';
            }
            break;
        }

        // Double-quoted or backtick string literal
        if b == b'"' || (!is_rust && !is_py && b == b'`') {
            let quote = b;
            out[i] = b' ';
            i += 1;
            while i < bytes.len() {
                let c = bytes[i];
                out[i] = b' ';
                if c == b'\\' && i + 1 < bytes.len() {
                    out[i + 1] = b' ';
                    i += 2;
                    continue;
                }
                i += 1;
                if c == quote {
                    break;
                }
            }
            continue;
        }

        // Single-quoted literal (in Rust, avoid confusing `'a` lifetimes with `'x'` char literals)
        if b == b'\'' {
            if is_rust {
                // Only mask if a matching `'` closes within 6 bytes (char/escape literal).
                let max_end = (i + 7).min(bytes.len());
                let mut close_idx = None;
                let mut k = i + 1;
                while k < max_end {
                    if bytes[k] == b'\\' {
                        k += 2;
                        continue;
                    }
                    if bytes[k] == b'\'' {
                        close_idx = Some(k);
                        break;
                    }
                    k += 1;
                }
                if let Some(end) = close_idx {
                    for slot in &mut out[i..=end] {
                        *slot = b' ';
                    }
                    i = end + 1;
                    continue;
                }
            } else {
                out[i] = b' ';
                i += 1;
                while i < bytes.len() {
                    let c = bytes[i];
                    out[i] = b' ';
                    if c == b'\\' && i + 1 < bytes.len() {
                        out[i + 1] = b' ';
                        i += 2;
                        continue;
                    }
                    i += 1;
                    if c == b'\'' {
                        break;
                    }
                }
                continue;
            }
        }

        i += 1;
    }

    String::from_utf8(out).unwrap_or_else(|_| " ".repeat(line.len()))
}

fn generate_line_mutations(line: &str, ext: &str) -> Vec<(String, String)> {
    let trimmed = line.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("use ")
        || trimmed.starts_with("import ")
        || trimmed.starts_with("from ")
        || trimmed.starts_with("package ")
        || trimmed.starts_with("#[")
        || trimmed.starts_with('@')
    {
        return Vec::new();
    }

    let masked = mask_strings_and_comments_preserving_offsets(line, ext);
    if masked.trim().is_empty() {
        return Vec::new();
    }

    let rules: &[(&str, &str, &str)] = &[
        ("===", "!==", "strict_eq_flip"),
        ("!==", "===", "strict_neq_flip"),
        (" is not None", " is None", "none_guard_flip"),
        (" is None", " is not None", "none_guard_flip"),
        (".is_some()", ".is_none()", "option_guard_flip"),
        (".is_none()", ".is_some()", "option_guard_flip"),
        (".is_ok()", ".is_err()", "result_guard_flip"),
        (".is_err()", ".is_ok()", "result_guard_flip"),
        ("==", "!=", "eq_flip"),
        ("!=", "==", "neq_flip"),
        (">=", "<", "gte_to_lt_boundary"),
        ("<=", ">", "lte_to_gt_boundary"),
        (" > ", " >= ", "gt_to_gte_boundary"),
        (" < ", " <= ", "lt_to_lte_boundary"),
        ("&&", "||", "logical_and_to_or"),
        ("||", "&&", "logical_or_to_and"),
        (" and ", " or ", "logical_and_to_or"),
        (" or ", " and ", "logical_or_to_and"),
        ("return true", "return false", "return_bool_flip"),
        ("return false", "return true", "return_bool_flip"),
        ("return True", "return False", "return_bool_flip"),
        ("return False", "return True", "return_bool_flip"),
        (" + ", " - ", "arith_add_to_sub"),
        (" - ", " + ", "arith_sub_to_add"),
    ];

    let mut covered_ranges: Vec<(usize, usize)> = Vec::new();
    let mut results = Vec::new();

    for &(needle, replacement, op_name) in rules {
        let mut search_from = 0usize;
        while let Some(rel_idx) = masked[search_from..].find(needle) {
            let start = search_from + rel_idx;
            let end = start + needle.len();
            search_from = end;

            // Avoid matching `==` inside `===` or `!=` inside `!==`
            if (needle == "==" || needle == "!=") && masked.as_bytes().get(end) == Some(&b'=') {
                continue;
            }
            if needle == "==" && start > 0 && matches!(masked.as_bytes()[start - 1], b'=' | b'!') {
                continue;
            }
            // Avoid mutating type annotations or generic bounds like `Result<T, E>` or `->`
            if (needle == " > " || needle == " < ") && masked.trim_start().starts_with("pub fn ") {
                continue;
            }

            let overlaps = covered_ranges
                .iter()
                .any(|&(cs, ce)| start < ce && end > cs);
            if overlaps {
                continue;
            }
            covered_ranges.push((start, end));

            let mut mutated = String::with_capacity(line.len() + replacement.len());
            mutated.push_str(&line[..start]);
            mutated.push_str(replacement);
            mutated.push_str(&line[end..]);
            if mutated != line {
                results.push((op_name.to_string(), mutated));
            }
        }
    }

    results
}

fn resolve_confined_regular_file_in_fork(fork_dir: &Path, rel_file: &str) -> Option<PathBuf> {
    let rel_path = Path::new(rel_file);
    if rel_path.is_absolute() {
        return None;
    }
    let mut cursor = fork_dir.to_path_buf();
    let mut saw_normal = false;
    for comp in rel_path.components() {
        match comp {
            Component::Normal(seg) => {
                saw_normal = true;
                cursor.push(seg);
                let meta = fs::symlink_metadata(&cursor).ok()?;
                if meta.file_type().is_symlink() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    if !saw_normal {
        return None;
    }
    let meta = fs::symlink_metadata(&cursor).ok()?;
    if !meta.file_type().is_file() || meta.file_type().is_symlink() {
        return None;
    }
    Some(cursor)
}

/// Synthesizes up to `max_mutants` diff-scoped semantic mutants across the candidate worktree,
/// round-robining across changed files so every modified module receives adequacy coverage.
pub fn synthesize_diff_scoped_mutants(
    worktree_dir: &Path,
    changed_lines: &BTreeMap<String, BTreeSet<usize>>,
    max_mutants: usize,
) -> Vec<PlannedMutant> {
    let cap = if max_mutants == 0 {
        DEFAULT_MAX_MUTANTS
    } else {
        max_mutants
    };

    let mut per_file_queues: Vec<Vec<PlannedMutant>> = Vec::new();
    for (rel_file, line_nums) in changed_lines {
        let Some(full_path) = resolve_confined_regular_file_in_fork(worktree_dir, rel_file) else {
            continue;
        };
        let Ok(content) = fs::read_to_string(&full_path) else {
            continue;
        };
        let ext = Path::new(rel_file)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let lines: Vec<&str> = content.lines().collect();

        let mut file_mutants = Vec::new();
        for &line_no in line_nums {
            if line_no == 0 || line_no > lines.len() {
                continue;
            }
            let orig_line = lines[line_no - 1];
            for (op_name, mutated_line) in generate_line_mutations(orig_line, &ext) {
                file_mutants.push(PlannedMutant {
                    mutant_id: String::new(),
                    rel_file: rel_file.clone(),
                    line_number: line_no,
                    operator: op_name,
                    original_line: orig_line.to_string(),
                    mutated_line,
                });
            }
        }
        if !file_mutants.is_empty() {
            per_file_queues.push(file_mutants);
        }
    }

    let mut selected = Vec::new();
    let mut round = 0usize;
    while selected.len() < cap {
        let mut any_taken = false;
        for queue in &per_file_queues {
            if let Some(mut item) = queue.get(round).cloned() {
                any_taken = true;
                item.mutant_id = format!("mut-{:02}", selected.len() + 1);
                selected.push(item);
                if selected.len() >= cap {
                    break;
                }
            }
        }
        if !any_taken {
            break;
        }
        round += 1;
    }

    selected
}

/// Auto-detects the workspace test command for a candidate fork when `explicit_test_cmd` is omitted.
pub fn detect_workspace_mutation_test_cmd(worktree_dir: &Path) -> Option<(String, Vec<String>)> {
    if worktree_dir.join("Cargo.toml").is_file() {
        return Some((
            "cargo test".to_string(),
            vec![
                "/bin/sh".to_string(),
                "-c".to_string(),
                "cargo test --quiet".to_string(),
            ],
        ));
    }

    let pkg_json = worktree_dir.join("package.json");
    if pkg_json.is_file() {
        if let Ok(raw) = fs::read_to_string(&pkg_json) {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                if val
                    .pointer("/scripts/test")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.trim().is_empty())
                {
                    return Some((
                        "npm test".to_string(),
                        vec![
                            "/bin/sh".to_string(),
                            "-c".to_string(),
                            "npm test --silent".to_string(),
                        ],
                    ));
                }
            }
        }
    }

    if worktree_dir.join("go.mod").is_file() {
        return Some((
            "go test ./...".to_string(),
            vec![
                "/bin/sh".to_string(),
                "-c".to_string(),
                "go test ./...".to_string(),
            ],
        ));
    }

    // Python (`tests/` or `test_*.py`)
    let has_py_tests = worktree_dir.join("tests").is_dir()
        || fs::read_dir(worktree_dir).ok().is_some_and(|entries| {
            entries.flatten().any(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                (name.starts_with("test_") && name.ends_with(".py")) || name.ends_with("_test.py")
            })
        });
    if has_py_tests {
        let cmd_str = if worktree_dir.join("tests").is_dir() {
            "PYTHONDONTWRITEBYTECODE=1 PYTHONPATH=. python3 -B -m unittest discover -s tests -p 'test*.py'".to_string()
        } else {
            "PYTHONDONTWRITEBYTECODE=1 PYTHONPATH=. python3 -B -m unittest discover -s . -p 'test*.py'".to_string()
        };
        return Some((
            "python3 -B -m unittest".to_string(),
            vec!["/bin/sh".to_string(), "-c".to_string(), cmd_str],
        ));
    }

    None
}

fn validate_and_resolve_git_commit(
    root_dir: &Path,
    raw_ref: &str,
    field_name: &str,
) -> Result<String, ProtocolError> {
    let trimmed = raw_ref.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(ProtocolError::InvalidConfig(format!(
            "invalid `{field_name}` git reference `{raw_ref}`: must be a valid commit/branch ref and must not start with `-`"
        )));
    }
    let out = Command::new("git")
        .current_dir(root_dir)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &format!("{trimmed}^{{commit}}"),
        ])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| ProtocolError::Operation(format!("failed running `git rev-parse`: {e}")))?;
    if !out.status.success() {
        return Err(ProtocolError::InvalidConfig(format!(
            "unknown or unresolvable `{field_name}` git commit reference `{trimmed}`"
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn compute_unified_git_diff(
    root_dir: &Path,
    baseline_sha: &str,
    candidate_sha: Option<&str>,
) -> Result<String, ProtocolError> {
    let mut cmd = Command::new("git");
    cmd.current_dir(root_dir)
        .args(["diff", "-U0", "--end-of-options", baseline_sha]);
    if let Some(cand) = candidate_sha {
        cmd.arg(cand);
    }
    let out = cmd
        .stdin(Stdio::null())
        .output()
        .map_err(|e| ProtocolError::Operation(format!("failed running `git diff`: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(ProtocolError::Operation(format!(
            "`git diff -U0` failed: {}",
            stderr.trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn resolve_default_refs(
    root_dir: &Path,
    req_base: Option<&str>,
    req_cand: Option<&str>,
    default_branch: &str,
) -> Result<(String, Option<String>), ProtocolError> {
    let raw_base = match req_base.map(str::trim).filter(|s| !s.is_empty()) {
        Some(explicit) => explicit.to_string(),
        None => {
            if validate_and_resolve_git_commit(root_dir, default_branch, "default_branch").is_ok() {
                default_branch.to_string()
            } else {
                "HEAD~1".to_string()
            }
        }
    };
    let base_sha = validate_and_resolve_git_commit(root_dir, &raw_base, "baseline_ref")?;

    let raw_cand = req_cand
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("WORKTREE");
    let cand_sha = if raw_cand.eq_ignore_ascii_case("WORKTREE") {
        None
    } else {
        Some(validate_and_resolve_git_commit(
            root_dir,
            raw_cand,
            "candidate_ref",
        )?)
    };
    Ok((base_sha, cand_sha))
}

fn write_mutated_line_in_fork(
    fork_dir: &Path,
    mutant: &PlannedMutant,
) -> Result<(), ProtocolError> {
    let target =
        resolve_confined_regular_file_in_fork(fork_dir, &mutant.rel_file).ok_or_else(|| {
            ProtocolError::InvalidConfig(format!(
                "refusing to mutate non-regular or symlinked path `{}`",
                mutant.rel_file
            ))
        })?;
    let raw = fs::read_to_string(&target).map_err(|e| {
        ProtocolError::Operation(format!(
            "failed reading `{}` in mutant fork: {e}",
            target.display()
        ))
    })?;
    let had_trailing_newline = raw.ends_with('\n');
    let mut lines: Vec<String> = raw.lines().map(ToString::to_string).collect();
    if mutant.line_number == 0 || mutant.line_number > lines.len() {
        return Err(ProtocolError::Operation(format!(
            "mutant line {} out of range for `{}`",
            mutant.line_number, mutant.rel_file
        )));
    }
    lines[mutant.line_number - 1] = mutant.mutated_line.clone();
    let mut updated = lines.join("\n");
    if had_trailing_newline {
        updated.push('\n');
    }
    // Remove before writing so any remaining hardlink is strictly unlinked rather than mutated in place,
    // and purge sibling `__pycache__` so same-length Python mutations (` - ` -> ` + `) never hit stale `.pyc`.
    if let Some(parent) = target.parent() {
        let pycache = parent.join("__pycache__");
        if pycache.is_dir() {
            let _ = fs::remove_dir_all(&pycache);
        }
    }
    let _ = fs::remove_file(&target);
    fs::write(&target, updated).map_err(|e| {
        ProtocolError::Operation(format!(
            "failed writing mutated `{}`: {e}",
            target.display()
        ))
    })
}

/// Runs diff-scoped parallel CoW mutation adequacy testing across isolated network-denied OS sandboxes.
pub async fn verify_diff_mutations_in_workspace(
    root_dir: &Path,
    _state_dir: &Path,
    default_branch: &str,
    config_max_mutants: usize,
    config_min_score_pct: Option<f64>,
    req: &VerifyDiffMutationsRequest,
) -> Result<DiffMutationReport, ProtocolError> {
    let (baseline_sha, candidate_sha) = resolve_default_refs(
        root_dir,
        req.baseline_ref.as_deref(),
        req.candidate_ref.as_deref(),
        default_branch,
    )?;
    let max_mutants = req.max_mutants.unwrap_or(config_max_mutants).clamp(1, 64);
    let min_required = req
        .min_mutation_score_pct
        .or(config_min_score_pct)
        .unwrap_or(DEFAULT_MIN_MUTATION_SCORE_PCT)
        .clamp(0.0, 100.0);

    let diff_text = compute_unified_git_diff(root_dir, &baseline_sha, candidate_sha.as_deref())?;
    let changed_lines = extract_added_line_numbers_from_unified_diff(&diff_text);
    let files_scanned = changed_lines.len();

    if changed_lines.is_empty() {
        return Ok(DiffMutationReport {
            files_scanned: 0,
            total_mutants: 0,
            killed_mutants: 0,
            survived_mutants: 0,
            mutation_score_pct: 100.0,
            min_required_score_pct: Some(min_required),
            parallel_workers: 0,
            mutants: Vec::new(),
            passed: true,
            summary: "0 diff-touched source files required mutation testing".to_string(),
        });
    }

    // Scratch root MUST live outside `root_dir` (`fw-fork` forbids `target_root` inside `source_dir`).
    let nonce = generate_csprng_nonce_hex16();
    let scratch_base = std::env::temp_dir().join(format!("forgeway-mut-{nonce}"));
    fs::create_dir_all(&scratch_base)
        .map_err(|e| ProtocolError::Operation(format!("create mut-scratch dir: {e}")))?;

    let cand_ref_for_fork = candidate_sha.as_deref().unwrap_or("WORKTREE");
    let outcome = run_parallel_cow_mutants_inner(
        root_dir,
        &scratch_base,
        cand_ref_for_fork,
        &changed_lines,
        files_scanned,
        max_mutants,
        min_required,
        req.test_cmd.as_deref(),
    )
    .await;

    let _ = fs::remove_dir_all(&scratch_base);
    outcome
}

#[allow(clippy::too_many_arguments)]
async fn run_parallel_cow_mutants_inner(
    root_dir: &Path,
    scratch_base: &Path,
    candidate_ref: &str,
    changed_lines: &BTreeMap<String, BTreeSet<usize>>,
    files_scanned: usize,
    max_mutants: usize,
    min_required: f64,
    explicit_test_cmd: Option<&str>,
) -> Result<DiffMutationReport, ProtocolError> {
    let fm = Arc::new(
        ForkManager::new(scratch_base.join("fm"))
            .map(|fm| fm.with_allow_unsealed(true))
            .map_err(|e| ProtocolError::Operation(format!("init mutant ForkManager: {e}")))?,
    );
    let forks_root = scratch_base.join("forks");
    fs::create_dir_all(&forks_root)
        .map_err(|e| ProtocolError::Operation(format!("create mutant forks_root: {e}")))?;

    // 1. Materialize one clean candidate CoW fork as the golden parent for all mutant forks.
    let base_fork = fm
        .create_fork_with_options(
            &ForkSpec {
                fork_id: "mut-golden-cand".to_string(),
                source_dir: root_dir.display().to_string(),
                target_root: forks_root.display().to_string(),
                backend: StorageBackendPreference::Auto,
                mask_pii: false,
                mask_salt: String::new(),
                virtual_time_offset_sec: 0,
                db_port: None,
                egress_stub_endpoint: None,
            },
            ForkCreateOptions {
                allow_unsealed: true,
                allow_copy_fallback: true,
            },
        )
        .map_err(|e| ProtocolError::Operation(format!("create golden candidate CoW fork: {e}")))?;
    let golden_cand_dir = PathBuf::from(&base_fork.fork_dir);
    let _ = decouple_hardlinks_in_worktree(&golden_cand_dir);
    if !candidate_ref.eq_ignore_ascii_case("WORKTREE") {
        if let Err(e) = materialize_git_ref_in_fork(&golden_cand_dir, candidate_ref) {
            let _ = fm.destroy_fork(&base_fork.fork_id);
            return Err(ProtocolError::from(e));
        }
    }

    let planned = synthesize_diff_scoped_mutants(&golden_cand_dir, changed_lines, max_mutants);
    if planned.is_empty() {
        let _ = fm.destroy_fork(&base_fork.fork_id);
        return Ok(DiffMutationReport {
            files_scanned,
            total_mutants: 0,
            killed_mutants: 0,
            survived_mutants: 0,
            mutation_score_pct: 100.0,
            min_required_score_pct: Some(min_required),
            parallel_workers: 0,
            mutants: Vec::new(),
            passed: true,
            summary: format!(
                "Scanned {files_scanned} changed file(s); 0 mutable guard/operator expressions on added lines"
            ),
        });
    }

    let resolved_test = match explicit_test_cmd.map(str::trim).filter(|s| !s.is_empty()) {
        Some(custom) => Some((
            custom.to_string(),
            vec!["/bin/sh".to_string(), "-c".to_string(), custom.to_string()],
        )),
        None => detect_workspace_mutation_test_cmd(&golden_cand_dir),
    };

    let Some((test_label, test_argv)) = resolved_test else {
        let _ = fm.destroy_fork(&base_fork.fork_id);
        let outcomes: Vec<MutantOutcome> = planned
            .into_iter()
            .map(|m| MutantOutcome {
                mutant_id: m.mutant_id,
                file: m.rel_file,
                line: m.line_number,
                operator: m.operator,
                original_snippet: m.original_line.trim().to_string(),
                mutated_snippet: m.mutated_line.trim().to_string(),
                killed: false,
                killed_by: None,
                duration_ms: 0,
            })
            .collect();
        let total = outcomes.len();
        return Ok(DiffMutationReport {
            files_scanned,
            total_mutants: total,
            killed_mutants: 0,
            survived_mutants: total,
            mutation_score_pct: 0.0,
            min_required_score_pct: Some(min_required),
            parallel_workers: 0,
            mutants: outcomes,
            passed: min_required <= 0.0,
            summary: format!(
                "0/{total} diff mutants killed (0.0% < {min_required:.1}%): no workspace test suite found"
            ),
        });
    };

    let backend = host_default_sandbox_backend();
    let mut inherited_env: BTreeMap<String, String> = std::env::vars().collect();
    inherited_env.insert("PYTHONDONTWRITEBYTECODE".to_string(), "1".to_string());

    // 2. Verify unmutated candidate passes its own test suite inside the network-denied sandbox!
    let baseline_check = run_command_in_sandbox(
        backend,
        &golden_cand_dir,
        &test_argv,
        &inherited_env,
        MUTANT_SANDBOX_TIMEOUT,
    )
    .await
    .map_err(|e| ProtocolError::Operation(format!("unmutated candidate sandbox check: {e}")))?;

    if !baseline_check.succeeded() {
        let _ = fm.destroy_fork(&base_fork.fork_id);
        return Err(ProtocolError::Operation(format!(
            "unmutated candidate failed test command `{test_label}` (exit={:?}, timed_out={}); fix failing tests before running diff mutation testing",
            baseline_check.exit_code, baseline_check.timed_out
        )));
    }

    // 3. Fan out across isolated CoW forks in parallel (`Semaphore`-bounded).
    let parallel_workers = DEFAULT_PARALLEL_WORKERS.min(planned.len()).max(1);
    let sem = Arc::new(Semaphore::new(parallel_workers));
    let mut join_set = JoinSet::new();

    for (idx, mutant) in planned.into_iter().enumerate() {
        let sem_cl = Arc::clone(&sem);
        let fm_cl = Arc::clone(&fm);
        let golden_src = golden_cand_dir.display().to_string();
        let forks_root_str = forks_root.display().to_string();
        let argv_cl = test_argv.clone();
        let label_cl = test_label.clone();
        let env_cl = inherited_env.clone();

        join_set.spawn(async move {
            let _permit = sem_cl
                .acquire_owned()
                .await
                .map_err(|e| ProtocolError::Operation(format!("semaphore closed: {e}")))?;
            let started = Instant::now();
            let fork_id = format!("mut-worker-{idx:02}");
            let worker_fork = fm_cl
                .create_fork_with_options(
                    &ForkSpec {
                        fork_id: fork_id.clone(),
                        source_dir: golden_src,
                        target_root: forks_root_str,
                        backend: StorageBackendPreference::Auto,
                        mask_pii: false,
                        mask_salt: String::new(),
                        virtual_time_offset_sec: 0,
                        db_port: None,
                        egress_stub_endpoint: None,
                    },
                    ForkCreateOptions {
                        allow_unsealed: true,
                        allow_copy_fallback: true,
                    },
                )
                .map_err(|e| ProtocolError::Operation(format!("create mutant CoW fork: {e}")))?;
            let worker_dir = PathBuf::from(&worker_fork.fork_dir);
            if worker_fork.backend_used == StorageBackendKind::HardlinkCopy {
                let _ = decouple_hardlinks_in_worktree(&worker_dir);
            }

            let write_res = write_mutated_line_in_fork(&worker_dir, &mutant);
            let exec_res = if write_res.is_ok() {
                Some(
                    run_command_in_sandbox(
                        backend,
                        &worker_dir,
                        &argv_cl,
                        &env_cl,
                        MUTANT_SANDBOX_TIMEOUT,
                    )
                    .await,
                )
            } else {
                None
            };

            let _ = fm_cl.destroy_fork(&fork_id);
            write_res?;

            let exec = exec_res
                .expect("checked is_ok")
                .map_err(|e| ProtocolError::Operation(format!("mutant sandbox exec: {e}")))?;
            let killed = !exec.succeeded();
            let duration_ms = started.elapsed().as_millis() as u64;

            Ok::<(usize, MutantOutcome), ProtocolError>((
                idx,
                MutantOutcome {
                    mutant_id: mutant.mutant_id,
                    file: mutant.rel_file,
                    line: mutant.line_number,
                    operator: mutant.operator,
                    original_snippet: mutant.original_line.trim().to_string(),
                    mutated_snippet: mutant.mutated_line.trim().to_string(),
                    killed,
                    killed_by: if killed {
                        Some(if exec.timed_out {
                            format!("{label_cl} (timeout)")
                        } else {
                            label_cl
                        })
                    } else {
                        None
                    },
                    duration_ms,
                },
            ))
        });
    }

    let mut indexed_outcomes = Vec::new();
    while let Some(joined) = join_set.join_next().await {
        let res =
            joined.map_err(|e| ProtocolError::Operation(format!("mutant worker panicked: {e}")))?;
        indexed_outcomes.push(res?);
    }
    let _ = fm.destroy_fork(&base_fork.fork_id);

    indexed_outcomes.sort_by_key(|(idx, _)| *idx);
    let mutants: Vec<MutantOutcome> = indexed_outcomes.into_iter().map(|(_, m)| m).collect();
    let total_mutants = mutants.len();
    let killed_mutants = mutants.iter().filter(|m| m.killed).count();
    let survived_mutants = total_mutants.saturating_sub(killed_mutants);
    let raw_score = ((killed_mutants as f64) / (total_mutants as f64)) * 100.0;
    let mutation_score_pct = (raw_score * 10.0).round() / 10.0;
    let passed = mutation_score_pct + 1e-6 >= min_required;

    let summary = format!(
        "{killed_mutants}/{total_mutants} diff mutants killed ({mutation_score_pct:.1}% score, min {min_required:.1}%, {parallel_workers} parallel CoW workers)"
    );

    Ok(DiffMutationReport {
        files_scanned,
        total_mutants,
        killed_mutants,
        survived_mutants,
        mutation_score_pct,
        min_required_score_pct: Some(min_required),
        parallel_workers,
        mutants,
        passed,
        summary,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_diff_parser_extracts_exact_added_lines_and_skips_tests() {
        let diff = "\
diff --git a/src/discount.py b/src/discount.py
--- a/src/discount.py
+++ b/src/discount.py
@@ -4,0 +5,3 @@
+def clamp_discount(total, discount):
+    if discount >= total:
+        return 0
diff --git a/tests/test_discount.py b/tests/test_discount.py
--- a/tests/test_discount.py
+++ b/tests/test_discount.py
@@ -1,0 +2,2 @@
+def test_it():
+    assert clamp_discount(10, 20) == 0
";
        let parsed = extract_added_line_numbers_from_unified_diff(diff);
        assert_eq!(parsed.len(), 1);
        assert_eq!(
            parsed.get("src/discount.py"),
            Some(&BTreeSet::from([5usize, 6, 7]))
        );
    }

    #[test]
    fn line_mutator_never_corrupts_string_literals_comments_or_rust_lifetimes() {
        let rust_line = r#"pub fn check<'a>(s: &'a str, x: i64) -> bool { x >= 10 && s != "a == b >= c" // x == 0"#;
        let muts = generate_line_mutations(rust_line, "rs");
        assert!(
            !muts.is_empty(),
            "expected mutations on code operators `>=`, `&&`, `!=`"
        );
        for (_op, mutated) in &muts {
            assert!(
                mutated.contains(r#""a == b >= c""#),
                "string literal was corrupted: {mutated}"
            );
            assert!(
                mutated.ends_with("// x == 0"),
                "trailing comment was corrupted: {mutated}"
            );
        }
    }

    #[test]
    fn git_ref_validator_rejects_option_injection_and_control_chars() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(
            validate_and_resolve_git_commit(tmp.path(), "--output=/tmp/evil", "baseline_ref")
                .is_err()
        );
        assert!(validate_and_resolve_git_commit(tmp.path(), "-n", "candidate_ref").is_err());
        assert!(validate_and_resolve_git_commit(tmp.path(), "HEAD\0bad", "baseline_ref").is_err());
    }
}
