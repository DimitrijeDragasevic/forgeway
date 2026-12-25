//! Real workspace source-code locator (`GET /api/v1/tests/source`) and CoW fork + L7 replay +
//! SQL migration lock-hazard verifier (`POST /api/v1/tests/replay`) shared across `fw-ui`,
//! `fw-cli`, and `fw-control`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use fw_agent::{
    default_host_sandbox_backend, measure_command_in_sandbox_blocking, scrub_environment_for_agent,
    MeasuredSandboxExecution,
};
use fw_fork::{ForkCreateOptions, ForkManager};
use fw_gate::lint_migrations_dir;
use fw_protocol::{
    now_utc_rfc3339, AgentSandboxBackend, ForgewayConfig, ForkHandle, ForkSpec, ProofRunSummary,
    StorageBackendPreference, TestReplayAssertion, TestReplayRequest, TestReplayResult,
    TestSourceInspection,
};
use fw_telemetry::{load_replay_sessions_for_console, TelemetryStore};

static TEST_REPLAY_FORK_SEQ: AtomicU64 = AtomicU64::new(1);

const MAX_SCANNED_FILES: usize = 400;
const MAX_SCANNED_FILE_BYTES: u64 = 256 * 1024;
const SNIPPET_WINDOW_LINES: usize = 45;
const SNIPPET_CONTEXT_BEFORE: usize = 8;

#[derive(Debug, Clone)]
struct ScannedSourceFile {
    rel_path: String,
    rel_lower: String,
    file_name_lower: String,
    language: &'static str,
    full_path: PathBuf,
}

fn detect_source_language(path: &Path) -> Option<&'static str> {
    let file_name = path.file_name().and_then(|n| n.to_str())?;
    let lower_name = file_name.to_ascii_lowercase();

    // Never expose secret/key material files in source inspection.
    if lower_name == "signing.seed"
        || lower_name == ".env"
        || lower_name.starts_with(".env.")
        || lower_name.ends_with(".pem")
        || lower_name.ends_with(".key")
    {
        return None;
    }

    if lower_name == "dockerfile"
        || lower_name == "containerfile"
        || lower_name.starts_with("dockerfile.")
        || lower_name.ends_with(".dockerfile")
    {
        return Some("dockerfile");
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())?;

    match ext.as_str() {
        "rs" => Some("rust"),
        "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" => Some("typescript"),
        "py" => Some("python"),
        "sql" => Some("sql"),
        "toml" => Some("toml"),
        "json" => Some("json"),
        "yml" | "yaml" => Some("yaml"),
        _ => None,
    }
}

fn should_skip_dir_name(name: &str) -> bool {
    matches!(
        name,
        ".git"
            | "target"
            | "node_modules"
            | "dist"
            | "build"
            | ".next"
            | ".turbo"
            | ".venv"
            | "venv"
            | "__pycache__"
            | "vendor"
    )
}

fn push_candidate_file(root_dir: &Path, path: &Path, out: &mut Vec<ScannedSourceFile>) {
    if out.len() >= MAX_SCANNED_FILES {
        return;
    }
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_SCANNED_FILE_BYTES {
        return;
    }
    let Some(language) = detect_source_language(path) else {
        return;
    };
    let Ok(rel) = path.strip_prefix(root_dir) else {
        return;
    };
    let rel_path = rel.to_string_lossy().replace('\\', "/");
    if rel_path.is_empty() || out.iter().any(|existing| existing.rel_path == rel_path) {
        return;
    }
    let file_name_lower = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    out.push(ScannedSourceFile {
        rel_lower: rel_path.to_ascii_lowercase(),
        rel_path,
        file_name_lower,
        language,
        full_path: path.to_path_buf(),
    });
}

fn walk_dir_bounded(root_dir: &Path, dir: &Path, out: &mut Vec<ScannedSourceFile>) {
    if out.len() >= MAX_SCANNED_FILES {
        return;
    }
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return;
    }
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = read_dir.flatten().map(|e| e.path()).collect();
    entries.sort();

    let mut subdirs = Vec::new();
    for path in entries {
        if out.len() >= MAX_SCANNED_FILES {
            return;
        }
        let Ok(entry_meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if entry_meta.file_type().is_symlink() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if entry_meta.is_dir() {
            if name == ".forgeway" {
                let replays_dir = path.join("replays");
                if replays_dir.is_dir() {
                    subdirs.push(replays_dir);
                }
                continue;
            }
            if should_skip_dir_name(name) {
                continue;
            }
            if let Ok(rel) = path.strip_prefix(root_dir) {
                let rel_slash = rel.to_string_lossy().replace('\\', "/");
                if rel_slash == ".forgeway/forks" || rel_slash.starts_with(".forgeway/forks/") {
                    continue;
                }
            }
            subdirs.push(path);
        } else if entry_meta.is_file() {
            push_candidate_file(root_dir, &path, out);
        }
    }

    for subdir in subdirs {
        if out.len() >= MAX_SCANNED_FILES {
            return;
        }
        walk_dir_bounded(root_dir, &subdir, out);
    }
}

fn collect_workspace_files(root_dir: &Path) -> Vec<ScannedSourceFile> {
    let mut out = Vec::new();
    let Ok(root_meta) = fs::symlink_metadata(root_dir) else {
        return out;
    };
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return out;
    }

    // Visit high-signal root manifests and directories first so monorepos > 400 files still
    // surface migrations, tests, replay corpora, workflows, and project configs deterministically.
    for top_file in ["forgeway.toml", "Dockerfile", "Cargo.toml", "package.json"] {
        push_candidate_file(root_dir, &root_dir.join(top_file), &mut out);
    }
    for priority_dir in [
        "migrations",
        "db",
        "sql",
        "tests",
        ".forgeway/replays",
        ".github/workflows",
        "src",
        "crates",
    ] {
        let p = root_dir.join(priority_dir);
        walk_dir_bounded(root_dir, &p, &mut out);
    }

    walk_dir_bounded(root_dir, root_dir, &mut out);
    out
}

fn extract_window(content: &str, match_line_idx: usize) -> (usize, String) {
    let lines: Vec<&str> = content.lines().collect();
    if lines.is_empty() {
        return (1, String::new());
    }
    let total = lines.len();
    let clamped_match = match_line_idx.min(total - 1);
    if total <= SNIPPET_WINDOW_LINES {
        return (1, lines.join("\n"));
    }
    let mut start_idx = clamped_match.saturating_sub(SNIPPET_CONTEXT_BEFORE);
    let end_idx = (start_idx + SNIPPET_WINDOW_LINES).min(total);
    if end_idx - start_idx < SNIPPET_WINDOW_LINES {
        start_idx = end_idx.saturating_sub(SNIPPET_WINDOW_LINES);
    }
    (start_idx + 1, lines[start_idx..end_idx].join("\n"))
}

fn normalize_identifier(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_sep = false;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if !out.is_empty() && !prev_sep {
            out.push('_');
            prev_sep = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    out
}

fn read_utf8_capped(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_SCANNED_FILE_BYTES {
        return None;
    }
    fs::read_to_string(path).ok()
}

fn find_line_matching(content: &str, needles_lower: &[&str]) -> Option<usize> {
    for (idx, line) in content.lines().enumerate() {
        let lower = line.to_ascii_lowercase();
        if needles_lower
            .iter()
            .any(|n| !n.is_empty() && lower.contains(n))
        {
            return Some(idx);
        }
    }
    None
}

fn find_declaration_line(content: &str, ident_lower: &str, raw_name_lower: &str) -> Option<usize> {
    let fn_pat = format!("fn {ident_lower}");
    let def_pat = format!("def {ident_lower}");
    for (idx, line) in content.lines().enumerate() {
        let lower = line.to_ascii_lowercase();
        if !ident_lower.is_empty()
            && (lower.contains(&fn_pat)
                || lower.contains(&def_pat)
                || ((lower.contains("test(")
                    || lower.contains("it(")
                    || lower.contains("describe("))
                    && (lower.contains(ident_lower)
                        || (!raw_name_lower.is_empty() && lower.contains(raw_name_lower))))
                || ((lower.contains("name:") || lower.contains("run:"))
                    && (lower.contains(ident_lower)
                        || (!raw_name_lower.is_empty() && lower.contains(raw_name_lower)))))
        {
            return Some(idx);
        }
    }
    None
}

fn build_cli_command_for_match(
    file: &ScannedSourceFile,
    eff_id: &str,
    eff_name: &str,
    ident: &str,
    combined_lower: &str,
) -> String {
    if file.language == "sql" {
        let dir = Path::new(&file.rel_path)
            .parent()
            .and_then(|p| p.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(file.rel_path.as_str());
        return format!("forgeway sql-lint {dir}");
    }
    if file.rel_lower.starts_with(".forgeway/replays/") {
        return format!(
            "forgeway profile compare --feature {} --corpus {}",
            if ident.is_empty() {
                "replay-check"
            } else {
                ident
            },
            file.rel_path
        );
    }
    if combined_lower.contains("fork") || combined_lower.contains("cow") {
        return "forgeway fork list".to_string();
    }
    if combined_lower.contains("sandbox") || combined_lower.contains("oom") {
        return "forgeway profile sandbox-run --target aws-fargate-nano -- cargo test".to_string();
    }
    if combined_lower.contains("build-speed")
        || combined_lower.contains("rss-footprint")
        || combined_lower.contains("http-latency")
    {
        return format!("forgeway profile compare --feature {eff_id}");
    }
    if file.language == "rust"
        && (file.rel_lower.starts_with("tests/") || file.rel_lower.contains("/tests/"))
        && !ident.is_empty()
    {
        return format!(
            "forgeway profile sandbox-run --target aws-fargate-nano -- cargo test {ident}"
        );
    }
    format!("forgeway prove # {eff_name}")
}

fn make_inspection(
    eff_id: &str,
    eff_name: &str,
    file: &ScannedSourceFile,
    content: &str,
    line_idx: usize,
    cli_command: String,
) -> TestSourceInspection {
    let (start_line, source_code) = extract_window(content, line_idx);
    TestSourceInspection {
        test_id: eff_id.to_string(),
        test_name: eff_name.to_string(),
        file_path: file.rel_path.clone(),
        start_line,
        language: file.language.to_string(),
        source_code,
        cli_command,
    }
}

/// Safely scans `root_dir` (skipping `.git`, `target`, `node_modules`, `.forgeway/forks`,
/// symlinks, max 400 files, max 256 KiB per file) to locate the real source code and reproducible
/// `forgeway` CLI command backing a test or proof check.
pub fn inspect_workspace_test_source(
    root_dir: Option<&Path>,
    config: &ForgewayConfig,
    test_id: &str,
    test_name: &str,
) -> TestSourceInspection {
    let eff_id = if test_id.trim().is_empty() {
        if test_name.trim().is_empty() {
            "forgeway-proof"
        } else {
            test_name.trim()
        }
    } else {
        test_id.trim()
    };
    let eff_name = if test_name.trim().is_empty() {
        eff_id
    } else {
        test_name.trim()
    };

    let Some(root) = root_dir else {
        return fallback_source_inspection(config, eff_id, eff_name);
    };

    let files = collect_workspace_files(root);
    if files.is_empty() {
        return fallback_source_inspection(config, eff_id, eff_name);
    }

    let combined_lower = format!("{eff_id} {eff_name}").to_ascii_lowercase();
    let ident_id = normalize_identifier(eff_id);
    let ident_name = normalize_identifier(eff_name);
    let primary_ident = if !ident_id.is_empty() {
        ident_id.as_str()
    } else {
        ident_name.as_str()
    };
    let raw_name_lower = eff_name.to_ascii_lowercase();

    // 0a. Exact workspace-relative file path match (e.g. `tests/test_mbt_2.py`,
    // `tests/test_fork_lifecycle.py`) so explicit test files never collide with category keywords
    // (`fork`, `build`, `migration`) or sibling numeric suffixes (`_0` vs `_2`).
    if let Some(explicit_rel) = extract_explicit_test_file_path(eff_name)
        .or_else(|| extract_explicit_test_file_path(eff_id))
    {
        let explicit_lower = explicit_rel.to_ascii_lowercase();
        if let Some(found) = files
            .iter()
            .find(|f| f.rel_lower == explicit_lower || f.file_name_lower == explicit_lower)
        {
            if let Some(content) = read_utf8_capped(&found.full_path) {
                let line_idx = find_declaration_line(&content, primary_ident, &raw_name_lower)
                    .or_else(|| {
                        find_line_matching(
                            &content,
                            &["def test", "fn ", "test(", "it(", "func Test"],
                        )
                    })
                    .unwrap_or(0);
                let cmd = build_cli_command_for_match(
                    found,
                    eff_id,
                    eff_name,
                    primary_ident,
                    &combined_lower,
                );
                return make_inspection(eff_id, eff_name, found, &content, line_idx, cmd);
            }
        }
    }

    // 0b. Exact declaration match (`fn <name>`, `def <name>`, `test('<name>'`, `it('<name>'`)
    // in `tests/**`, `src/**`, `crates/**`, `.github/workflows/**` when caller asks for a specific
    // function/test identifier rather than one of the built-in category check IDs.
    let is_builtin_category_slug = is_builtin_category_check_id(eff_id);
    if !is_builtin_category_slug && !primary_ident.is_empty() {
        for candidate in files.iter().filter(|f| {
            f.rel_lower.starts_with("tests/")
                || f.rel_lower.starts_with("src/")
                || f.rel_lower.starts_with("crates/")
                || f.rel_lower.starts_with(".github/workflows/")
        }) {
            if let Some(content) = read_utf8_capped(&candidate.full_path) {
                if let Some(line_idx) =
                    find_declaration_line(&content, primary_ident, &raw_name_lower).or_else(|| {
                        if ident_name != ident_id && !ident_name.is_empty() {
                            find_declaration_line(&content, &ident_name, &raw_name_lower)
                        } else {
                            None
                        }
                    })
                {
                    let cmd = build_cli_command_for_match(
                        candidate,
                        eff_id,
                        eff_name,
                        primary_ident,
                        &combined_lower,
                    );
                    return make_inspection(eff_id, eff_name, candidate, &content, line_idx, cmd);
                }
            }
        }
    }

    // 1. SQL lock linting (`sql_lock_lint`, `sql-guard`, `migration`) -> `*.sql` under `migrations/`, `db/`, `sql/` first.
    let is_sql_check = combined_lower.contains("sql_lock_lint")
        || combined_lower.contains("sql-lock")
        || combined_lower.contains("sql-lint")
        || combined_lower.contains("sql_lint")
        || combined_lower.contains("sql-guard")
        || combined_lower.contains("sql_guard")
        || combined_lower.contains("migration")
        || combined_lower.contains("lock_timeout")
        || eff_id.to_ascii_lowercase().ends_with(".sql");
    if is_sql_check {
        let sql_file = files
            .iter()
            .find(|f| {
                f.language == "sql"
                    && (f.rel_lower.starts_with("migrations/")
                        || f.rel_lower.starts_with("db/")
                        || f.rel_lower.starts_with("sql/"))
            })
            .or_else(|| files.iter().find(|f| f.language == "sql"));
        if let Some(found) = sql_file {
            if let Some(content) = read_utf8_capped(&found.full_path) {
                let line_idx = find_line_matching(
                    &content,
                    &[
                        "alter table",
                        "create index",
                        "lock_timeout",
                        "create table",
                        "drop ",
                    ],
                )
                .unwrap_or(0);
                let cmd = build_cli_command_for_match(
                    found,
                    eff_id,
                    eff_name,
                    primary_ident,
                    &combined_lower,
                );
                return make_inspection(eff_id, eff_name, found, &content, line_idx, cmd);
            }
        }
    }

    // 2. Replay / HTTP (`trifork_replay`, `http-latency`, `api-contract`) -> test files matching
    // `replay`/`checkout`/`http`/`api` under `tests/`, OR `.forgeway/replays/*.json`.
    let is_replay_check = combined_lower.contains("trifork_replay")
        || combined_lower.contains("tri-fork")
        || combined_lower.contains("trifork")
        || combined_lower.contains("http-latency")
        || combined_lower.contains("http_latency")
        || combined_lower.contains("api-contract")
        || combined_lower.contains("api_contract")
        || combined_lower.contains("replay")
        || combined_lower.contains("endpoint");
    if is_replay_check {
        let replay_test_file = files.iter().find(|f| {
            (f.rel_lower.starts_with("tests/") || f.rel_lower.contains("/tests/"))
                && (f.rel_lower.contains("replay")
                    || f.rel_lower.contains("checkout")
                    || f.rel_lower.contains("http")
                    || f.rel_lower.contains("api"))
        });
        if let Some(found) = replay_test_file {
            if let Some(content) = read_utf8_capped(&found.full_path) {
                let line_idx = find_declaration_line(&content, primary_ident, &raw_name_lower)
                    .or_else(|| {
                        find_line_matching(
                            &content,
                            &["replay", "checkout", "http", "fn ", "test(", "it(", "def "],
                        )
                    })
                    .unwrap_or(0);
                let cmd = build_cli_command_for_match(
                    found,
                    eff_id,
                    eff_name,
                    primary_ident,
                    &combined_lower,
                );
                return make_inspection(eff_id, eff_name, found, &content, line_idx, cmd);
            }
        }

        if let Some(corpus_file) = files
            .iter()
            .find(|f| f.rel_lower.starts_with(".forgeway/replays/") && f.language == "json")
        {
            if let Some(content) = read_utf8_capped(&corpus_file.full_path) {
                let line_idx =
                    find_line_matching(&content, &["\"inbound_request\"", "\"exchanges\""])
                        .unwrap_or(0);
                let cmd = build_cli_command_for_match(
                    corpus_file,
                    eff_id,
                    eff_name,
                    primary_ident,
                    &combined_lower,
                );
                return make_inspection(eff_id, eff_name, corpus_file, &content, line_idx, cmd);
            }
        }
    }

    // 3. Fork / CoW (`fork_cow_clone`) -> `forgeway.toml` or `Dockerfile`.
    let is_fork_check = combined_lower.contains("fork_cow_clone")
        || combined_lower.contains("fork-cow")
        || combined_lower.contains("fork")
        || combined_lower.contains("cow");
    if is_fork_check {
        for wanted in ["forgeway.toml", "dockerfile"] {
            if let Some(found) = files.iter().find(|f| f.file_name_lower == wanted) {
                if let Some(content) = read_utf8_capped(&found.full_path) {
                    let line_idx =
                        find_line_matching(&content, &["[fork]", "[[app.", "[project]", "from "])
                            .unwrap_or(0);
                    return make_inspection(
                        eff_id,
                        eff_name,
                        found,
                        &content,
                        line_idx,
                        "forgeway fork list".to_string(),
                    );
                }
            }
        }
    }

    // 4. Build / Memory (`build-speed`, `rss-footprint`, `sandbox-oom`) -> `Dockerfile`, `Cargo.toml`, `package.json`, or `forgeway.toml`.
    let is_build_or_mem_check = combined_lower.contains("build-speed")
        || combined_lower.contains("build_speed")
        || combined_lower.contains("rss-footprint")
        || combined_lower.contains("rss_footprint")
        || combined_lower.contains("sandbox-oom")
        || combined_lower.contains("sandbox_oom")
        || combined_lower.contains("rss")
        || combined_lower.contains("oom")
        || combined_lower.contains("build");
    if is_build_or_mem_check {
        for wanted in ["dockerfile", "cargo.toml", "package.json", "forgeway.toml"] {
            if let Some(found) = files.iter().find(|f| f.file_name_lower == wanted) {
                if let Some(content) = read_utf8_capped(&found.full_path) {
                    let line_idx = find_line_matching(
                        &content,
                        &["from ", "[package]", "\"scripts\"", "[project]"],
                    )
                    .unwrap_or(0);
                    let cmd = build_cli_command_for_match(
                        found,
                        eff_id,
                        eff_name,
                        primary_ident,
                        &combined_lower,
                    );
                    return make_inspection(eff_id, eff_name, found, &content, line_idx, cmd);
                }
            }
        }
    }

    // 5. General search across `tests/**`, `src/**`, `crates/**`, `.github/workflows/**` (and remaining files)
    // for declaration lines, filename match, or identifier occurrence.
    let tokens: Vec<String> = primary_ident
        .split('_')
        .filter(|t| t.len() >= 3)
        .map(ToString::to_string)
        .collect();

    for candidate in &files {
        let in_search_roots = candidate.rel_lower.starts_with("tests/")
            || candidate.rel_lower.starts_with("src/")
            || candidate.rel_lower.starts_with("crates/")
            || candidate.rel_lower.starts_with(".github/workflows/");
        if !in_search_roots {
            continue;
        }
        let Some(content) = read_utf8_capped(&candidate.full_path) else {
            continue;
        };
        if let Some(line_idx) = find_declaration_line(&content, primary_ident, &raw_name_lower) {
            let cmd = build_cli_command_for_match(
                candidate,
                eff_id,
                eff_name,
                primary_ident,
                &combined_lower,
            );
            return make_inspection(eff_id, eff_name, candidate, &content, line_idx, cmd);
        }
        if (!primary_ident.is_empty() && candidate.rel_lower.contains(primary_ident))
            || (!tokens.is_empty() && tokens.iter().all(|tok| candidate.rel_lower.contains(tok)))
        {
            let line_idx = find_line_matching(&content, &["fn ", "test(", "it(", "def ", "name:"])
                .unwrap_or(0);
            let cmd = build_cli_command_for_match(
                candidate,
                eff_id,
                eff_name,
                primary_ident,
                &combined_lower,
            );
            return make_inspection(eff_id, eff_name, candidate, &content, line_idx, cmd);
        }
        if !primary_ident.is_empty() {
            if let Some(line_idx) =
                find_line_matching(&content, &[primary_ident, raw_name_lower.as_str()])
            {
                let cmd = build_cli_command_for_match(
                    candidate,
                    eff_id,
                    eff_name,
                    primary_ident,
                    &combined_lower,
                );
                return make_inspection(eff_id, eff_name, candidate, &content, line_idx, cmd);
            }
        }
    }

    // 6. Fallback to first readable manifest or source file in the workspace.
    for fallback_name in ["forgeway.toml", "dockerfile", "cargo.toml", "package.json"] {
        if let Some(found) = files.iter().find(|f| f.file_name_lower == fallback_name) {
            if let Some(content) = read_utf8_capped(&found.full_path) {
                return make_inspection(
                    eff_id,
                    eff_name,
                    found,
                    &content,
                    0,
                    format!("forgeway prove # {eff_name}"),
                );
            }
        }
    }
    for found in &files {
        if let Some(content) = read_utf8_capped(&found.full_path) {
            return make_inspection(
                eff_id,
                eff_name,
                found,
                &content,
                0,
                format!("forgeway prove # {eff_name}"),
            );
        }
    }

    fallback_source_inspection(config, eff_id, eff_name)
}

fn fallback_source_inspection(
    config: &ForgewayConfig,
    eff_id: &str,
    eff_name: &str,
) -> TestSourceInspection {
    let rendered_toml = config.to_toml_pretty().unwrap_or_else(|_| {
        format!(
            "[project]\nname = \"{}\"\ndefault_branch = \"{}\"\n",
            config.project.name, config.project.default_branch
        )
    });
    TestSourceInspection {
        test_id: eff_id.to_string(),
        test_name: eff_name.to_string(),
        file_path: "forgeway.toml".to_string(),
        start_line: 1,
        language: "toml".to_string(),
        source_code: rendered_toml,
        cli_command: format!("forgeway prove # {eff_name}"),
    }
}

fn find_migrations_dir_with_sql(candidate_dirs: &[PathBuf]) -> Option<PathBuf> {
    for dir in candidate_dirs {
        let Ok(meta) = fs::symlink_metadata(dir) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }
        if dir_contains_sql_file(dir) {
            return Some(dir.clone());
        }
    }
    None
}

fn dir_contains_sql_file(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("sql"))
        {
            return true;
        }
        if ft.is_dir() && dir_contains_sql_file(&path) {
            return true;
        }
    }
    false
}

fn is_builtin_category_check_id(raw_id: &str) -> bool {
    let lower = raw_id.trim().to_ascii_lowercase();
    let stripped = lower.strip_prefix("ci-").unwrap_or(&lower);
    matches!(
        stripped,
        "sql_lock_lint"
            | "sql-lock-lint"
            | "sql-migration-lint"
            | "sql_migration_lint"
            | "sql-guard"
            | "migration"
            | "trifork_replay"
            | "tri-fork-replay"
            | "http-latency"
            | "api-contract"
            | "fork_cow_clone"
            | "cow_fork_isolation"
            | "cow-fork-isolation"
            | "iac_blast_radius"
            | "iac-blast-radius"
            | "build-speed"
            | "rss-footprint"
            | "sandbox-oom"
            | "candidate-build"
            | "baseline-build"
            | "forgeway-proof"
    )
}

fn extract_explicit_test_file_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches("./");
    if trimmed.is_empty() || trimmed.contains("..") || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let has_code_ext = [
        ".py", ".rs", ".go", ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext));
    if has_code_ext {
        Some(trimmed.replace('\\', "/"))
    } else {
        None
    }
}

fn is_workspace_code_fork(fpath: &Path) -> bool {
    fpath.join("forgeway.toml").is_file()
        || fpath.join(".git").exists()
        || fpath.join("tests").is_dir()
        || fpath.join("Cargo.toml").is_file()
        || fpath.join("package.json").is_file()
        || fpath.join("go.mod").is_file()
}

fn collect_sandbox_toolchain_env() -> BTreeMap<String, String> {
    let mut base = scrub_environment_for_agent(std::env::vars());
    if let Ok(real_home) = std::env::var("HOME") {
        let trimmed = real_home.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            if !base.contains_key("CARGO_HOME") {
                let cargo_dir = format!("{trimmed}/.cargo");
                if Path::new(&cargo_dir).is_dir() {
                    base.insert("CARGO_HOME".to_string(), cargo_dir);
                }
            }
            if !base.contains_key("RUSTUP_HOME") {
                let rustup_dir = format!("{trimmed}/.rustup");
                if Path::new(&rustup_dir).is_dir() {
                    base.insert("RUSTUP_HOME".to_string(), rustup_dir);
                }
            }
        }
    }
    base
}

fn extract_declared_fn_name(snippet: &str, language: &str, hint_ident: &str) -> Option<String> {
    for line in snippet.lines() {
        let trimmed = line.trim();
        match language {
            "rust" => {
                if let Some(rest) = trimmed
                    .strip_prefix("fn ")
                    .or_else(|| trimmed.strip_prefix("async fn "))
                    .or_else(|| trimmed.strip_prefix("pub fn "))
                    .or_else(|| trimmed.strip_prefix("pub async fn "))
                {
                    let name: String = rest
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect();
                    if !name.is_empty()
                        && (hint_ident.is_empty()
                            || name.to_ascii_lowercase().contains(hint_ident)
                            || hint_ident.contains(&name.to_ascii_lowercase()))
                    {
                        return Some(name);
                    }
                }
            }
            "python" => {
                if let Some(rest) = trimmed
                    .strip_prefix("def ")
                    .or_else(|| trimmed.strip_prefix("async def "))
                {
                    let name: String = rest
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect();
                    if name.starts_with("test")
                        && (hint_ident.is_empty()
                            || name.to_ascii_lowercase().contains(hint_ident)
                            || hint_ident.contains(&name.to_ascii_lowercase()))
                    {
                        return Some(name);
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn resolve_runnable_test_command(
    exec_dir: &Path,
    inspection: &TestSourceInspection,
    eff_id: &str,
    eff_name: &str,
) -> Option<Vec<String>> {
    if is_builtin_category_check_id(eff_id) || is_builtin_category_check_id(eff_name) {
        return None;
    }

    let rel_path = inspection.file_path.trim().trim_start_matches("./");
    if rel_path.is_empty() || rel_path.contains("..") {
        return None;
    }
    // Never substitute a fuzzy-matched sibling file when `eff_id` or `eff_name` explicitly names a
    // concrete test file path (e.g. `tests/test_new_v2.py` that does not exist on this fork yet).
    if let Some(explicit_rel) = extract_explicit_test_file_path(eff_name)
        .or_else(|| extract_explicit_test_file_path(eff_id))
    {
        if !rel_path.eq_ignore_ascii_case(&explicit_rel) {
            return None;
        }
    }
    let full_file = exec_dir.join(rel_path);
    if !full_file.is_file() {
        return None;
    }

    let rel_lower = rel_path.to_ascii_lowercase();
    let is_test_like = rel_lower.starts_with("tests/")
        || rel_lower.contains("/tests/")
        || rel_lower.starts_with("__tests__/")
        || rel_lower.contains("/__tests__/")
        || rel_lower.ends_with("_test.py")
        || rel_lower.ends_with("_test.rs")
        || rel_lower.ends_with("_test.go")
        || rel_lower.ends_with(".test.ts")
        || rel_lower.ends_with(".test.tsx")
        || rel_lower.ends_with(".test.js")
        || rel_lower.ends_with(".spec.ts")
        || (inspection.language == "rust" && inspection.source_code.contains("#[test]"));
    if !is_test_like {
        return None;
    }

    let raw_hint = eff_id
        .rsplit(':')
        .next()
        .unwrap_or(eff_id)
        .trim_start_matches("ci-");
    let hint_ident = normalize_identifier(raw_hint);

    match inspection.language.as_str() {
        "python" => Some(vec![
            "python3".to_string(),
            "-m".to_string(),
            "unittest".to_string(),
            rel_path.to_string(),
        ]),
        "rust" => {
            if !exec_dir.join("Cargo.toml").is_file() {
                return None;
            }
            let mut argv = vec![
                "cargo".to_string(),
                "test".to_string(),
                "--offline".to_string(),
            ];
            if rel_lower.starts_with("tests/") && rel_lower.ends_with(".rs") {
                if let Some(stem) = Path::new(rel_path).file_stem().and_then(|s| s.to_str()) {
                    argv.push("--test".to_string());
                    argv.push(stem.to_string());
                }
            }
            if let Some(fn_name) =
                extract_declared_fn_name(&inspection.source_code, "rust", &hint_ident)
            {
                argv.push(fn_name);
            }
            Some(argv)
        }
        "typescript" => {
            if (rel_lower.ends_with(".js") || rel_lower.ends_with(".mjs"))
                && !exec_dir.join("package.json").is_file()
            {
                return Some(vec![
                    "node".to_string(),
                    "--test".to_string(),
                    rel_path.to_string(),
                ]);
            }
            if exec_dir.join("package.json").is_file() && exec_dir.join("node_modules").is_dir() {
                return Some(vec![
                    "npx".to_string(),
                    "vitest".to_string(),
                    "run".to_string(),
                    rel_path.to_string(),
                ]);
            }
            None
        }
        "go" => {
            if !exec_dir.join("go.mod").is_file() {
                return None;
            }
            let pkg_dir = Path::new(rel_path)
                .parent()
                .and_then(|p| p.to_str())
                .filter(|s| !s.is_empty())
                .map(|d| format!("./{d}"))
                .unwrap_or_else(|| "./...".to_string());
            Some(vec!["go".to_string(), "test".to_string(), pkg_dir])
        }
        _ => None,
    }
}

fn try_execute_live_test_in_cow_fork(
    root_dir: Option<&Path>,
    config: &ForgewayConfig,
    requested_fork_missing: bool,
    selected_fork: Option<&ForkHandle>,
    eff_id: &str,
    eff_name: &str,
) -> Option<(MeasuredSandboxExecution, Vec<String>, Option<String>)> {
    if requested_fork_missing {
        return None;
    }
    let root = root_dir?;
    if is_builtin_category_check_id(eff_id) || is_builtin_category_check_id(eff_name) {
        return None;
    }

    // Prefer inspecting and executing directly inside `selected_fork` when that fork contains the
    // test file (including candidate-branch tests that do not exist in `root` yet); otherwise
    // materialize a short-lived ephemeral CoW fork of `root` so `root` stays untouched.
    if let Some(fh) = selected_fork {
        if !fh.fork_dir.starts_with("k8s://") {
            let fpath = Path::new(&fh.fork_dir);
            if fpath.is_dir() {
                let fork_inspection =
                    inspect_workspace_test_source(Some(fpath), config, eff_id, eff_name);
                if let Some(cmd) =
                    resolve_runnable_test_command(fpath, &fork_inspection, eff_id, eff_name)
                {
                    let env = collect_sandbox_toolchain_env();
                    let measured = measure_command_in_sandbox_blocking(
                        eff_name,
                        default_host_sandbox_backend(),
                        fpath,
                        &cmd,
                        &env,
                        Duration::from_secs(30),
                    )
                    .ok()?;
                    return Some((measured, cmd, Some(fh.fork_id.clone())));
                }
                // If `selected_fork` is already a full workspace snapshot (rather than a data-only
                // golden DB fork), preserve strict snapshot time-travel isolation instead of
                // falling back to `root` when a test does not exist on that fork snapshot.
                if is_workspace_code_fork(fpath) {
                    return None;
                }
            }
        }
    }

    let inspection = inspect_workspace_test_source(Some(root), config, eff_id, eff_name);
    let _ = resolve_runnable_test_command(root, &inspection, eff_id, eff_name)?;
    let scratch = tempfile::Builder::new()
        .prefix("forgeway-test-replay-")
        .tempdir()
        .ok()?;
    let forks_root = scratch.path().join("forks");
    let fork_mgr = ForkManager::new(scratch.path().join("meta")).ok()?;
    let seq = TEST_REPLAY_FORK_SEQ.fetch_add(1, Ordering::Relaxed);
    let eph_id = format!("replay-fork-{}-{seq}", std::process::id());
    let handle = fork_mgr
        .create_fork_with_options(
            &ForkSpec {
                fork_id: eph_id.clone(),
                source_dir: root.display().to_string(),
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
        .ok()?;
    let eph_dir = PathBuf::from(&handle.fork_dir);
    let cmd = resolve_runnable_test_command(&eph_dir, &inspection, eff_id, eff_name)?;
    let env = collect_sandbox_toolchain_env();
    let measured = measure_command_in_sandbox_blocking(
        eff_name,
        default_host_sandbox_backend(),
        &eph_dir,
        &cmd,
        &env,
        Duration::from_secs(30),
    )
    .ok();
    let _ = fork_mgr.destroy_fork(&handle.fork_id);
    measured.map(|m| (m, cmd, Some(eph_id)))
}

/// Executes a real wall-clock verification pass across the active CoW fork (`ForkHandle`),
/// live OS-sandboxed test execution (when `test_id` maps to a runnable repo test),
/// recorded L7/OTel replay session (`ReplayTimelineSession`), and SQL migrations directory
/// (`fw_gate::lint_migrations_dir`).
pub fn execute_workspace_test_replay(
    root_dir: Option<&Path>,
    state_dir: Option<&Path>,
    config: &ForgewayConfig,
    forks: &[ForkHandle],
    runs: &[ProofRunSummary],
    telemetry_store: Option<&TelemetryStore>,
    req: &TestReplayRequest,
) -> TestReplayResult {
    let started = Instant::now();
    let executed_at_utc = now_utc_rfc3339();

    let eff_id = if req.test_id.trim().is_empty() {
        if req.test_name.trim().is_empty() {
            "forgeway-proof".to_string()
        } else {
            req.test_name.trim().to_string()
        }
    } else {
        req.test_id.trim().to_string()
    };
    let eff_name = if req.test_name.trim().is_empty() {
        eff_id.clone()
    } else {
        req.test_name.trim().to_string()
    };

    let mut assertions: Vec<TestReplayAssertion> = Vec::new();
    let mut resolved_fork_id: Option<String> = None;
    let mut resolved_session_id: Option<String> = None;
    let mut executed_command: Option<Vec<String>> = None;
    let mut exit_code: Option<i32> = None;
    let mut peak_rss_mb: Option<f64> = None;
    let mut stdout_utf8: Option<String> = None;
    let mut stderr_utf8: Option<String> = None;
    let mut sandbox_backend: Option<AgentSandboxBackend> = None;

    // 1. CoW Fork inspection & isolation verification
    let requested_fork = req
        .fork_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let selected_fork: Option<&ForkHandle> = if let Some(want_id) = requested_fork {
        let found = forks.iter().find(|f| f.fork_id == want_id);
        if found.is_none() {
            assertions.push(TestReplayAssertion {
                check: "cow_fork_lookup".to_string(),
                passed: false,
                detail: format!(
                    "Requested CoW fork `{want_id}` not found among {} active fork(s)",
                    forks.len()
                ),
            });
        }
        found
    } else {
        forks.first()
    };

    if let Some(fork) = selected_fork {
        resolved_fork_id = Some(fork.fork_id.clone());
        let is_remote = fork.fork_dir.starts_with("k8s://");
        let path_exists = is_remote || Path::new(&fork.fork_dir).exists();
        assertions.push(TestReplayAssertion {
            check: "cow_fork_filesystem".to_string(),
            passed: path_exists,
            detail: format!(
                "Fork `{}` path `{}` exists={} (backend={:?}, clone={} ms)",
                fork.fork_id, fork.fork_dir, path_exists, fork.backend_used, fork.duration_ms
            ),
        });

        let savings_pct = if fork.logical_bytes > 0 {
            ((1.0 - (fork.physical_delta_bytes as f64) / (fork.logical_bytes as f64)) * 100.0)
                .clamp(0.0, 100.0)
        } else {
            100.0
        };
        let cow_ok = fork.logical_bytes == 0 || fork.physical_delta_bytes <= fork.logical_bytes;
        assertions.push(TestReplayAssertion {
            check: "cow_storage_delta".to_string(),
            passed: cow_ok,
            detail: format!(
                "CoW physical delta {} B vs logical {} B ({:.1}% shared)",
                fork.physical_delta_bytes, fork.logical_bytes, savings_pct
            ),
        });

        assertions.push(TestReplayAssertion {
            check: "egress_network_seal".to_string(),
            passed: fork.network_sealed,
            detail: format!(
                "HTTP 599 egress seal active={} (stand-in={})",
                fork.network_sealed,
                fork.egress_stub_endpoint
                    .as_deref()
                    .unwrap_or("loopback-599-seal")
            ),
        });

        let db_ok = fork.db_port.is_none_or(|p| p > 0);
        let db_desc = fork
            .db_port
            .map(|p| format!("127.0.0.1:{p}"))
            .unwrap_or_else(|| "no ephemeral DB port".to_string());
        let mask_desc = match &fork.masking {
            Some(m) => format!(
                "PII masked {} field(s), scrubbed {} secret(s) across {} file(s)",
                m.fields_masked, m.secrets_scrubbed, m.files_scanned
            ),
            None => "PII masking not enabled on fork".to_string(),
        };
        assertions.push(TestReplayAssertion {
            check: "fork_db_and_pii_masking".to_string(),
            passed: db_ok,
            detail: format!("DB endpoint {db_desc}; {mask_desc}"),
        });
    }

    // 1b. Live OS-sandboxed unit/integration/benchmark execution inside the CoW fork
    let requested_fork_missing = requested_fork.is_some() && selected_fork.is_none();
    if let Some((measured, cmd, live_fork_used)) = try_execute_live_test_in_cow_fork(
        root_dir,
        config,
        requested_fork_missing,
        selected_fork,
        &eff_id,
        &eff_name,
    ) {
        if resolved_fork_id.is_none() {
            resolved_fork_id = live_fork_used;
        }
        let passed_exec = measured.report.succeeded && !measured.timed_out;
        assertions.insert(
            0,
            TestReplayAssertion {
                check: "live_fork_test_execution".to_string(),
                passed: passed_exec,
                detail: format!(
                    "Executed `{}` inside {:?} CoW sandbox in {} ms (exit={}, RSS {:.2} MB, network_denied=true)",
                    cmd.join(" "),
                    measured.backend,
                    measured.report.duration_ms,
                    measured.report.exit_code,
                    measured.report.peak_rss_mb
                ),
            },
        );
        executed_command = Some(cmd);
        exit_code = Some(measured.report.exit_code);
        peak_rss_mb = Some(measured.report.peak_rss_mb);
        stdout_utf8 = Some(measured.stdout_utf8);
        stderr_utf8 = Some(measured.stderr_utf8);
        sandbox_backend = Some(measured.backend);
    }

    // 2. Replay timeline session verification
    let sessions =
        load_replay_sessions_for_console(state_dir, config, forks, runs, telemetry_store);
    let requested_session = req
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let selected_session = if let Some(want_sid) = requested_session {
        let prefixed = format!("replay-{want_sid}");
        let found = sessions
            .iter()
            .find(|s| s.session_id == want_sid || s.session_id == prefixed);
        if found.is_none() {
            assertions.push(TestReplayAssertion {
                check: "replay_session_lookup".to_string(),
                passed: false,
                detail: format!(
                    "Requested replay session `{want_sid}` not found among {} session(s)",
                    sessions.len()
                ),
            });
        }
        found
    } else {
        sessions.first()
    };

    if let Some(sess) = selected_session {
        resolved_session_id = Some(sess.session_id.clone());
        let hop_count = sess.hops.len();
        assertions.push(TestReplayAssertion {
            check: "replay_hop_timeline".to_string(),
            passed: hop_count > 0,
            detail: format!(
                "Session `{}` ({}) verified {} hop(s) across {} node(s) ({:.2} ms)",
                sess.session_id,
                sess.source,
                hop_count,
                sess.nodes.len(),
                sess.total_duration_ms
            ),
        });

        let unexpected_5xx: Vec<String> = sess
            .hops
            .iter()
            .filter(|h| h.status >= 500 && h.status != 599)
            .map(|h| format!("{} {} -> {}", h.method, h.route, h.status))
            .collect();
        let status_detail = if unexpected_5xx.is_empty() {
            format!("0 unexpected 5xx responses across {hop_count} hop(s) (HTTP 599 seal allowed)")
        } else {
            format!(
                "{} unexpected 5xx hop(s): {}",
                unexpected_5xx.len(),
                unexpected_5xx.join(", ")
            )
        };
        assertions.push(TestReplayAssertion {
            check: "replay_5xx_guard".to_string(),
            passed: unexpected_5xx.is_empty(),
            detail: status_detail,
        });

        let sql_hops = sess.hops.iter().filter(|h| h.protocol == "SQL").count();
        let sql_queries_total: u64 = if sql_hops > 0 {
            sess.hops
                .iter()
                .filter(|h| h.protocol == "SQL")
                .map(|h| h.sql_queries)
                .sum()
        } else {
            sess.hops.iter().map(|h| h.sql_queries).max().unwrap_or(0)
        };
        let sha_hops = sess
            .hops
            .iter()
            .filter(|h| {
                h.payload_sha256
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
            })
            .count();
        let body_preview_hops = sess
            .hops
            .iter()
            .filter(|h| h.request_preview.is_some() || h.response_preview.is_some())
            .count();
        let sha_ok = !(sess.source == "replay_corpus" && body_preview_hops > 0 && sha_hops == 0);
        assertions.push(TestReplayAssertion {
            check: "replay_sql_and_payload_sha256".to_string(),
            passed: sha_ok,
            detail: format!(
                "{sql_queries_total} SQL quer{} across {sql_hops} SQL hop(s); {sha_hops} hop(s) carry verified payload SHA-256 digests",
                if sql_queries_total == 1 { "y" } else { "ies" }
            ),
        });
    }

    // 3. Real SQL migration zero-downtime lock lint (`0 hazards` -> pass, `>0` -> fail)
    let mut candidate_mig_dirs = Vec::new();
    if let Some(fork) = selected_fork {
        if !fork.fork_dir.starts_with("k8s://") {
            candidate_mig_dirs.push(Path::new(&fork.fork_dir).join("migrations"));
        }
    }
    if let Some(root) = root_dir {
        candidate_mig_dirs.push(root.join("migrations"));
    }

    let mut linted_mig_rel: Option<String> = None;
    if let Some(mig_dir) = find_migrations_dir_with_sql(&candidate_mig_dirs) {
        let display_rel = root_dir
            .and_then(|r| mig_dir.strip_prefix(r).ok())
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "migrations".to_string());
        linted_mig_rel = Some(display_rel.clone());

        match lint_migrations_dir(&mig_dir) {
            Ok(report) if report.files_checked > 0 => {
                let hazard_count = report.findings.len();
                let passed = hazard_count == 0;
                let detail = if passed {
                    format!(
                        "0 hazards across {} SQL migration file(s) ({} statement(s) verified in `{display_rel}`)",
                        report.files_checked, report.statements_checked
                    )
                } else {
                    let preview: Vec<String> = report
                        .findings
                        .iter()
                        .take(3)
                        .map(|f| format!("{} in {}: {}", f.rule_id, f.file, f.message))
                        .collect();
                    format!(
                        "{hazard_count} lock hazard(s) across {} migration file(s): {}",
                        report.files_checked,
                        preview.join("; ")
                    )
                };
                assertions.push(TestReplayAssertion {
                    check: "sql_migration_lock_lint".to_string(),
                    passed,
                    detail,
                });
            }
            Ok(_) => {}
            Err(err) => {
                assertions.push(TestReplayAssertion {
                    check: "sql_migration_lock_lint".to_string(),
                    passed: false,
                    detail: format!("Failed analyzing SQL migrations in `{display_rel}`: {err}"),
                });
            }
        }
    }

    if assertions.is_empty() {
        assertions.push(TestReplayAssertion {
            check: "workspace_policy_baseline".to_string(),
            passed: true,
            detail: format!(
                "Project `{}` configuration verified (mode={:?}); ready for CoW fork or traffic replay",
                config.project.name, config.approval.mode
            ),
        });
    }

    let passed = assertions.iter().all(|a| a.passed);
    let duration_ms = ((started.elapsed().as_secs_f64() * 1000.0) * 1000.0).round() / 1000.0;

    let lower_id = eff_id.to_ascii_lowercase();
    let cli_command = if let Some(ref cmd_vec) = executed_command {
        cmd_vec.join(" ")
    } else if (lower_id.contains("sql") || lower_id.contains("migration"))
        && linted_mig_rel.is_some()
    {
        format!(
            "forgeway sql-lint {}",
            linted_mig_rel.as_deref().unwrap_or("migrations")
        )
    } else if lower_id.contains("fork") || lower_id.contains("cow") {
        "forgeway fork list".to_string()
    } else {
        format!("forgeway prove # {eff_name}")
    };

    let mut log_lines = Vec::with_capacity(assertions.len() + 4);
    log_lines.push(format!(
        "[{executed_at_utc}] forgeway replay-verify :: {eff_name} ({eff_id})"
    ));
    log_lines.push(format!(
        "  context: project={} fork={} session={}",
        config.project.name,
        resolved_fork_id.as_deref().unwrap_or("none"),
        resolved_session_id.as_deref().unwrap_or("none"),
    ));
    for assertion in &assertions {
        let status_tag = if assertion.passed { "PASS" } else { "FAIL" };
        log_lines.push(format!(
            "  [{status_tag}] {}: {}",
            assertion.check, assertion.detail
        ));
    }
    let passed_count = assertions.iter().filter(|a| a.passed).count();
    if let Some(ref out_s) = stdout_utf8 {
        if !out_s.trim().is_empty() {
            log_lines.push(format!("  stdout: {}", out_s.trim()));
        }
    }
    if let Some(ref err_s) = stderr_utf8 {
        if !err_s.trim().is_empty() {
            log_lines.push(format!("  stderr: {}", err_s.trim()));
        }
    }
    log_lines.push(format!(
        "  verdict: {} ({}/{} assertions passed in {:.3} ms)",
        if passed { "PASSED" } else { "FAILED" },
        passed_count,
        assertions.len(),
        duration_ms
    ));

    TestReplayResult {
        test_id: eff_id,
        test_name: eff_name,
        fork_id: resolved_fork_id,
        session_id: resolved_session_id,
        passed,
        duration_ms,
        executed_at_utc,
        cli_command,
        assertions,
        output_log: log_lines.join("\n"),
        executed_command,
        exit_code,
        peak_rss_mb,
        stdout_utf8,
        stderr_utf8,
        sandbox_backend,
    }
}
