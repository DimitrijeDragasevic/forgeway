//! Cross-language Test-Impact Selection Engine (`tia`) spanning Rust (`.rs`),
//! TypeScript/JavaScript (`.ts`, `.tsx`, `.js`, `.jsx`), Go (`.go`), and Python (`.py`).
//!
//! Provides conservative 0-miss fallback to the full test suite whenever global build
//! or configuration manifests change, and otherwise computes the transitive reverse
//! dependency closure over cross-file module/import edges.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;
use std::time::Instant;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::error::RolloutError;
use crate::flaky_store::{FlakyTestStore, TestQuarantineStatus};

const GLOBAL_BUILD_CONFIG_FILES: &[&str] = &[
    "Cargo.toml",
    "Cargo.lock",
    "package.json",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "tsconfig.json",
    "go.mod",
    "go.sum",
    "pyproject.toml",
    "makefast.toml",
];

const IGNORED_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "dist",
    "build",
    ".next",
    ".venv",
    "venv",
    "__pycache__",
    ".tox",
    ".mypy_cache",
    ".pytest_cache",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceLang {
    Rust,
    TsJs,
    Go,
    Python,
}

#[derive(Debug, Clone)]
struct IndexedFile {
    rel_path: String,
    lang: SourceLang,
    content: String,
    is_test: bool,
}

/// Selects the sorted list of test files impacted by `changed_files` under `repo_root`.
///
/// - Walks `.rs`, `.ts`, `.tsx`, `.js`, `.jsx`, `.go`, and `.py` files.
/// - If any global build/config manifest changed (`Cargo.toml`, `Cargo.lock`, `package.json`,
///   `go.mod`, `pyproject.toml`, `makefast.toml`, etc.), returns **all** discovered test files.
/// - Otherwise builds a cross-file import/module dependency graph, computes the transitive
///   reverse closure from `changed_files`, and returns the sorted impacted test files.
pub fn select_impacted_tests(
    repo_root: &Path,
    changed_files: &[String],
) -> Result<Vec<String>, RolloutError> {
    if !repo_root.exists() || !repo_root.is_dir() {
        return Err(RolloutError::InvalidInput(format!(
            "repo_root does not exist or is not a directory: {}",
            repo_root.display()
        )));
    }

    if changed_files.is_empty() {
        return Ok(Vec::new());
    }

    let mut files_by_path: BTreeMap<String, IndexedFile> = BTreeMap::new();
    let mut crate_name_to_src: BTreeMap<String, String> = BTreeMap::new();
    let mut go_module_name: Option<String> = None;

    walk_repo(
        repo_root,
        repo_root,
        &mut files_by_path,
        &mut crate_name_to_src,
        &mut go_module_name,
    )?;

    let all_tests: BTreeSet<String> = files_by_path
        .values()
        .filter(|f| f.is_test)
        .map(|f| f.rel_path.clone())
        .collect();

    let mut normalized_changed: Vec<String> = Vec::new();
    for raw_p in changed_files {
        let trimmed = raw_p.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('/') || trimmed.starts_with('\\') {
            return Err(RolloutError::InvalidInput(format!(
                "changed_files entry `{raw_p}` must be repo-relative, not absolute"
            )));
        }
        let slashed = trimmed.replace('\\', "/");
        let mut parts: Vec<&str> = Vec::new();
        for seg in slashed.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    if parts.pop().is_none() {
                        return Err(RolloutError::InvalidInput(format!(
                            "changed_files entry `{raw_p}` escapes repository root"
                        )));
                    }
                }
                s => parts.push(s),
            }
        }
        let norm = parts.join("/");
        if !norm.is_empty() {
            normalized_changed.push(norm);
        }
    }

    // Conservative 0-miss fallback on any global build/config manifest modification.
    if normalized_changed.iter().any(|p| is_global_config_file(p)) {
        return Ok(all_tests.into_iter().collect());
    }

    let all_paths: BTreeSet<String> = files_by_path.keys().cloned().collect();
    // `reverse_deps[dependency]` -> set of files that import/depend on `dependency`.
    let mut reverse_deps: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    // Index Go files by directory for intra-package and package-import coupling.
    let mut go_files_by_dir: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for file in files_by_path.values() {
        if file.lang == SourceLang::Go {
            let dir = parent_rel_dir(&file.rel_path);
            go_files_by_dir
                .entry(dir)
                .or_default()
                .push(file.rel_path.clone());
        }
    }

    // Intra-package Go coupling: `*_test.go` in dir D depends on every non-test `.go` in D,
    // and sibling non-test `.go` files in D share package scope.
    for go_files in go_files_by_dir.values() {
        let non_tests: Vec<&String> = go_files
            .iter()
            .filter(|p| files_by_path.get(*p).is_some_and(|f| !f.is_test))
            .collect();
        for f_path in go_files {
            for &nt_path in &non_tests {
                if f_path != nt_path {
                    add_dependency(&mut reverse_deps, f_path, nt_path);
                }
            }
        }
    }

    for file in files_by_path.values() {
        let deps = match file.lang {
            SourceLang::Rust => extract_rust_dependencies(file, &all_paths, &crate_name_to_src),
            SourceLang::TsJs => extract_ts_js_dependencies(file, &all_paths),
            SourceLang::Python => extract_python_dependencies(file, &all_paths),
            SourceLang::Go => {
                extract_go_dependencies(file, &go_files_by_dir, go_module_name.as_deref())
            }
        };
        for dep in deps {
            if dep != file.rel_path {
                add_dependency(&mut reverse_deps, &file.rel_path, &dep);
            }
        }
    }

    // Transitive reverse closure from `normalized_changed`.
    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    for changed in normalized_changed {
        if visited.insert(changed.clone()) {
            queue.push_back(changed);
        }
    }

    while let Some(curr) = queue.pop_front() {
        if let Some(dependents) = reverse_deps.get(&curr) {
            for dependent in dependents {
                if visited.insert(dependent.clone()) {
                    queue.push_back(dependent.clone());
                }
            }
        }
    }

    let impacted: Vec<String> = visited
        .into_iter()
        .filter(|p| all_tests.contains(p))
        .collect();
    Ok(impacted)
}

/// A single impacted test command executed by [`execute_impacted_tests_and_record_flakes`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TiaTestCommand {
    pub test_name: String,
    pub language: String,
    pub program: String,
    pub args: Vec<String>,
}

impl TiaTestCommand {
    /// Creates an explicit program + arguments test invocation.
    pub fn new(
        test_name: impl Into<String>,
        language: impl Into<String>,
        program: impl Into<String>,
        args: Vec<String>,
    ) -> Self {
        Self {
            test_name: test_name.into(),
            language: language.into(),
            program: program.into(),
            args,
        }
    }

    /// Creates a POSIX shell test command executed via `sh -c <script>`.
    pub fn shell(
        test_name: impl Into<String>,
        language: impl Into<String>,
        script: impl Into<String>,
    ) -> Self {
        Self {
            test_name: test_name.into(),
            language: language.into(),
            program: "sh".to_string(),
            args: vec!["-c".to_string(), script.into()],
        }
    }
}

/// Execution result for one test invocation inside [`TiaRunReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TiaTestExecution {
    pub test_name: String,
    pub language: String,
    pub commit_sha: String,
    pub passed: bool,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
    pub quarantine_status: TestQuarantineStatus,
    pub quarantined: bool,
}

/// Structured summary returned by [`execute_impacted_tests_and_record_flakes`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TiaRunReport {
    pub commit_sha: String,
    pub total_executed: usize,
    pub passed_count: usize,
    pub failed_count: usize,
    pub blocking_failures: Vec<String>,
    pub newly_quarantined_tests: Vec<String>,
    pub quarantined_tests: Vec<String>,
    pub executions: Vec<TiaTestExecution>,
    /// `true` when zero non-quarantined (blocking) tests failed.
    pub gate_passed: bool,
}

/// Executes each selected [`TiaTestCommand`] under `working_dir`, records pass/fail per
/// `(test_name, commit_sha)` into `flaky_store`, automatically quarantines any test that
/// exhibits both pass and fail on the identical `commit_sha`, and returns a structured
/// [`TiaRunReport`].
pub fn execute_impacted_tests_and_record_flakes(
    working_dir: &Path,
    commit_sha: &str,
    commands: &[TiaTestCommand],
    flaky_store: &FlakyTestStore,
) -> Result<TiaRunReport, RolloutError> {
    if !working_dir.exists() || !working_dir.is_dir() {
        return Err(RolloutError::InvalidInput(format!(
            "working_dir does not exist or is not a directory: {}",
            working_dir.display()
        )));
    }
    let sha_trimmed = commit_sha.trim();
    if sha_trimmed.is_empty() {
        return Err(RolloutError::InvalidInput(
            "commit_sha must not be empty".to_string(),
        ));
    }

    let mut executions = Vec::with_capacity(commands.len());
    let mut passed_count = 0usize;
    let mut failed_count = 0usize;
    let mut newly_quarantined_set: BTreeSet<String> = BTreeSet::new();
    let mut quarantined_set: BTreeSet<String> = BTreeSet::new();
    let mut failed_names: BTreeSet<String> = BTreeSet::new();

    for cmd in commands {
        let test_trimmed = cmd.test_name.trim();
        if test_trimmed.is_empty() {
            return Err(RolloutError::InvalidInput(
                "TiaTestCommand.test_name must not be empty".to_string(),
            ));
        }
        let prog_trimmed = cmd.program.trim();
        if prog_trimmed.is_empty() {
            return Err(RolloutError::InvalidInput(format!(
                "TiaTestCommand.program must not be empty for test '{test_trimmed}'"
            )));
        }

        let was_quarantined = flaky_store.is_quarantined(test_trimmed)?;

        let started = Instant::now();
        let output = Command::new(prog_trimmed)
            .args(&cmd.args)
            .current_dir(working_dir)
            .output()?;
        let duration_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;

        let passed = output.status.success();
        let exit_code = output.status.code();
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();

        let status = flaky_store.record_test_observation(
            test_trimmed,
            &cmd.language,
            sha_trimmed,
            passed,
        )?;
        let quarantined = status == TestQuarantineStatus::QuarantinedFlake;

        if passed {
            passed_count += 1;
        } else {
            failed_count += 1;
            failed_names.insert(test_trimmed.to_string());
        }

        if quarantined {
            quarantined_set.insert(test_trimmed.to_string());
            if !was_quarantined {
                newly_quarantined_set.insert(test_trimmed.to_string());
            }
        }

        executions.push(TiaTestExecution {
            test_name: test_trimmed.to_string(),
            language: cmd.language.clone(),
            commit_sha: sha_trimmed.to_string(),
            passed,
            exit_code,
            stdout,
            stderr,
            duration_ms,
            quarantine_status: status,
            quarantined,
        });
    }

    // Reconcile blocking failures against final post-batch quarantine state so a test
    // that failed on attempt 1 and passed on attempt 2 of the same SHA is quarantined
    // rather than treated as a deterministic blocking failure.
    let mut blocking_failures = Vec::new();
    for test_name in failed_names {
        if flaky_store.is_quarantined(&test_name)? {
            quarantined_set.insert(test_name);
        } else {
            blocking_failures.push(test_name);
        }
    }

    let gate_passed = blocking_failures.is_empty();
    Ok(TiaRunReport {
        commit_sha: sha_trimmed.to_string(),
        total_executed: executions.len(),
        passed_count,
        failed_count,
        blocking_failures,
        newly_quarantined_tests: newly_quarantined_set.into_iter().collect(),
        quarantined_tests: quarantined_set.into_iter().collect(),
        executions,
        gate_passed,
    })
}

fn add_dependency(
    reverse_deps: &mut BTreeMap<String, BTreeSet<String>>,
    dependent: &str,
    dependency: &str,
) {
    reverse_deps
        .entry(dependency.to_string())
        .or_default()
        .insert(dependent.to_string());
}

fn walk_repo(
    repo_root: &Path,
    current_dir: &Path,
    files_by_path: &mut BTreeMap<String, IndexedFile>,
    crate_name_to_src: &mut BTreeMap<String, String>,
    go_module_name: &mut Option<String>,
) -> Result<(), RolloutError> {
    let mut entries: Vec<_> = std::fs::read_dir(current_dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let path = entry.path();
        let file_type = entry.file_type()?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();

        if file_type.is_dir() {
            if IGNORED_DIRS.contains(&name_str.as_ref()) {
                continue;
            }
            walk_repo(
                repo_root,
                &path,
                files_by_path,
                crate_name_to_src,
                go_module_name,
            )?;
            continue;
        }

        if !file_type.is_file() {
            continue;
        }

        let rel_path = path
            .strip_prefix(repo_root)
            .map_err(|e| RolloutError::InvalidInput(e.to_string()))?
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");

        if name_str == "Cargo.toml" {
            if let Ok(raw) = std::fs::read_to_string(&path) {
                if let Some(pkg_name) = parse_cargo_package_name(&raw) {
                    let parent = parent_rel_dir(&rel_path);
                    let src_dir = if parent.is_empty() {
                        "src".to_string()
                    } else {
                        format!("{parent}/src")
                    };
                    crate_name_to_src.insert(pkg_name.replace('-', "_"), src_dir);
                }
            }
            continue;
        }

        if name_str == "go.mod" && go_module_name.is_none() {
            if let Ok(raw) = std::fs::read_to_string(&path) {
                *go_module_name = parse_go_module_name(&raw);
            }
            continue;
        }

        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default();
        let Some(lang) = classify_lang(ext) else {
            continue;
        };

        let content = match std::fs::read_to_string(&path) {
            Ok(c) => c,
            Err(_) => continue,
        };
        let is_test = classify_test_file(&rel_path, &name_str, lang, &content);
        files_by_path.insert(
            rel_path.clone(),
            IndexedFile {
                rel_path,
                lang,
                content,
                is_test,
            },
        );
    }

    Ok(())
}

fn classify_lang(ext: &str) -> Option<SourceLang> {
    match ext {
        "rs" => Some(SourceLang::Rust),
        "ts" | "tsx" | "js" | "jsx" => Some(SourceLang::TsJs),
        "go" => Some(SourceLang::Go),
        "py" => Some(SourceLang::Python),
        _ => None,
    }
}

fn classify_test_file(rel_path: &str, file_name: &str, lang: SourceLang, content: &str) -> bool {
    if matches!(file_name, "__init__.py" | "conftest.py" | "mod.rs") {
        if lang == SourceLang::Rust && file_name == "mod.rs" {
            return has_rust_cfg_test(content);
        }
        return false;
    }

    let in_tests_dir = rel_path
        .split('/')
        .any(|seg| seg == "tests" || seg == "__tests__");
    if in_tests_dir {
        return true;
    }

    match lang {
        SourceLang::Rust => file_name.ends_with("_test.rs") || has_rust_cfg_test(content),
        SourceLang::Go => file_name.ends_with("_test.go"),
        SourceLang::Python => {
            (file_name.starts_with("test_") && file_name.ends_with(".py"))
                || file_name.ends_with("_test.py")
        }
        SourceLang::TsJs => {
            const SUFFIXES: &[&str] = &[
                ".test.ts",
                ".spec.ts",
                ".test.tsx",
                ".spec.tsx",
                ".test.js",
                ".spec.js",
                ".test.jsx",
                ".spec.jsx",
                "_test.ts",
                "_test.js",
            ];
            SUFFIXES.iter().any(|s| file_name.ends_with(s))
        }
    }
}

fn has_rust_cfg_test(content: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"#\s*\[\s*cfg\s*\([^)]*\btest\b[^)]*\)\s*\]").expect("valid regex")
    });
    let stripped = strip_slash_line_comments(content);
    re.is_match(&stripped)
}

fn is_global_config_file(rel_path: &str) -> bool {
    let base = rel_path.rsplit('/').next().unwrap_or(rel_path);
    GLOBAL_BUILD_CONFIG_FILES.contains(&base)
}

fn normalize_rel_path(raw: &str) -> String {
    let replaced = raw.trim().replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for seg in replaced.split('/') {
        match seg {
            "" | "." => continue,
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn parent_rel_dir(rel_path: &str) -> String {
    match rel_path.rsplit_once('/') {
        Some((dir, _)) => dir.to_string(),
        None => String::new(),
    }
}

fn join_rel(base: &str, child: &str) -> String {
    if base.is_empty() {
        normalize_rel_path(child)
    } else {
        normalize_rel_path(&format!("{base}/{child}"))
    }
}

fn strip_slash_line_comments(content: &str) -> String {
    let mut out = String::with_capacity(content.len());
    for line in content.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") {
            out.push('\n');
            continue;
        }
        if let Some((code, _)) = line.split_once("//") {
            out.push_str(code);
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

// ---------------------------------------------------------------------------
// TypeScript / JavaScript Dependency Extraction
// ---------------------------------------------------------------------------

fn extract_ts_js_dependencies(
    file: &IndexedFile,
    all_paths: &BTreeSet<String>,
) -> BTreeSet<String> {
    static STATIC_RE: OnceLock<Regex> = OnceLock::new();
    static DYNAMIC_RE: OnceLock<Regex> = OnceLock::new();

    let static_re = STATIC_RE.get_or_init(|| {
        Regex::new(r#"(?m)(?:import|export)\s+(?:[\s\S]*?\s+from\s+)?['"]([^'"]+)['"]"#)
            .expect("valid ts static import regex")
    });
    let dynamic_re = DYNAMIC_RE.get_or_init(|| {
        Regex::new(r#"(?:require|import)\s*\(\s*['"]([^'"]+)['"]\s*\)"#)
            .expect("valid ts dynamic import regex")
    });

    let stripped = strip_slash_line_comments(&file.content);
    let base_dir = parent_rel_dir(&file.rel_path);
    let mut deps = BTreeSet::new();

    for cap in static_re
        .captures_iter(&stripped)
        .chain(dynamic_re.captures_iter(&stripped))
    {
        let spec = &cap[1];
        for resolved in resolve_ts_specifier(&base_dir, spec, all_paths) {
            deps.insert(resolved);
        }
    }
    deps
}

fn resolve_ts_specifier(base_dir: &str, spec: &str, all_paths: &BTreeSet<String>) -> Vec<String> {
    let mut candidate_roots = Vec::new();
    if spec.starts_with("./") || spec.starts_with("../") {
        candidate_roots.push(join_rel(base_dir, spec));
    } else if let Some(rest) = spec.strip_prefix("@/").or_else(|| spec.strip_prefix("~/")) {
        candidate_roots.push(join_rel("src", rest));
        candidate_roots.push(normalize_rel_path(rest));
    } else {
        candidate_roots.push(normalize_rel_path(spec));
        candidate_roots.push(join_rel("src", spec));
    }

    let mut hits = Vec::new();
    for root in candidate_roots {
        if root.is_empty() {
            continue;
        }
        if all_paths.contains(&root) {
            hits.push(root.clone());
        }
        let stem = root
            .strip_suffix(".js")
            .or_else(|| root.strip_suffix(".jsx"))
            .unwrap_or(&root);
        for ext in ["ts", "tsx", "js", "jsx"] {
            let with_ext = format!("{stem}.{ext}");
            if all_paths.contains(&with_ext) {
                hits.push(with_ext);
            }
            let index_file = format!("{stem}/index.{ext}");
            if all_paths.contains(&index_file) {
                hits.push(index_file);
            }
        }
    }
    hits
}

// ---------------------------------------------------------------------------
// Python Dependency Extraction
// ---------------------------------------------------------------------------

fn extract_python_dependencies(
    file: &IndexedFile,
    all_paths: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut deps = BTreeSet::new();
    let base_dir = parent_rel_dir(&file.rel_path);

    // Pytest `conftest.py` inheritance from current and ancestor directories.
    if file.is_test {
        let mut cursor = base_dir.clone();
        loop {
            let conf = join_rel(&cursor, "conftest.py");
            if all_paths.contains(&conf) {
                deps.insert(conf);
            }
            if cursor.is_empty() {
                break;
            }
            cursor = parent_rel_dir(&cursor);
        }
    }

    for raw_line in file.content.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }

        if let Some(rest) = line.strip_prefix("from ") {
            if let Some((mod_part, import_part)) = rest.split_once(" import ") {
                let mod_trimmed = mod_part.trim();
                let dots = mod_trimmed.chars().take_while(|&c| c == '.').count();
                let mod_tail = &mod_trimmed[dots..];
                let imported_names: Vec<&str> = import_part
                    .trim()
                    .trim_matches(|c| c == '(' || c == ')')
                    .split(',')
                    .map(|s| s.split_whitespace().next().unwrap_or(""))
                    .filter(|s| !s.is_empty() && *s != "*")
                    .collect();

                if dots > 0 {
                    let mut rel_root = base_dir.clone();
                    for _ in 1..dots {
                        rel_root = parent_rel_dir(&rel_root);
                    }
                    let mod_rel = mod_tail.replace('.', "/");
                    let target_base = if mod_rel.is_empty() {
                        rel_root
                    } else {
                        join_rel(&rel_root, &mod_rel)
                    };
                    resolve_python_module_candidates(
                        &target_base,
                        &imported_names,
                        all_paths,
                        &mut deps,
                    );
                } else {
                    let mod_rel = mod_tail.replace('.', "/");
                    for prefix in ["", "src"] {
                        let target_base = join_rel(prefix, &mod_rel);
                        resolve_python_module_candidates(
                            &target_base,
                            &imported_names,
                            all_paths,
                            &mut deps,
                        );
                    }
                    if !base_dir.is_empty() {
                        let local_base = join_rel(&base_dir, &mod_rel);
                        resolve_python_module_candidates(
                            &local_base,
                            &imported_names,
                            all_paths,
                            &mut deps,
                        );
                    }
                }
            }
        } else if let Some(rest) = line.strip_prefix("import ") {
            for item in rest.split(',') {
                let mod_name = item.split_whitespace().next().unwrap_or("").trim();
                if mod_name.is_empty() {
                    continue;
                }
                let mod_rel = mod_name.replace('.', "/");
                for prefix in ["", "src", base_dir.as_str()] {
                    let target = join_rel(prefix, &mod_rel);
                    resolve_python_module_candidates(&target, &[], all_paths, &mut deps);
                }
            }
        }
    }

    deps
}

fn resolve_python_module_candidates(
    target_base: &str,
    imported_names: &[&str],
    all_paths: &BTreeSet<String>,
    deps: &mut BTreeSet<String>,
) {
    if !target_base.is_empty() {
        let py_file = format!("{target_base}.py");
        if all_paths.contains(&py_file) {
            deps.insert(py_file);
        }
        let init_file = format!("{target_base}/__init__.py");
        if all_paths.contains(&init_file) {
            deps.insert(init_file);
        }
    }
    for &name in imported_names {
        let sub_base = join_rel(target_base, name);
        let sub_py = format!("{sub_base}.py");
        if all_paths.contains(&sub_py) {
            deps.insert(sub_py);
        }
        let sub_init = format!("{sub_base}/__init__.py");
        if all_paths.contains(&sub_init) {
            deps.insert(sub_init);
        }
    }
}

// ---------------------------------------------------------------------------
// Go Dependency Extraction
// ---------------------------------------------------------------------------

fn extract_go_dependencies(
    file: &IndexedFile,
    go_files_by_dir: &BTreeMap<String, Vec<String>>,
    go_module_name: Option<&str>,
) -> BTreeSet<String> {
    static QUOTED_RE: OnceLock<Regex> = OnceLock::new();
    let quoted_re = QUOTED_RE.get_or_init(|| Regex::new(r#""([^"]+)""#).expect("valid regex"));

    let stripped = strip_slash_line_comments(&file.content);
    let mut import_specs = Vec::new();
    let mut in_import_block = false;

    for line in stripped.lines() {
        let trimmed = line.trim();
        if in_import_block {
            if trimmed.starts_with(')') {
                in_import_block = false;
                continue;
            }
            for cap in quoted_re.captures_iter(trimmed) {
                import_specs.push(cap[1].to_string());
            }
        } else if let Some(rest) = trimmed.strip_prefix("import") {
            let rest_t = rest.trim_start();
            if rest_t.starts_with('(') {
                in_import_block = true;
                for cap in quoted_re.captures_iter(rest_t) {
                    import_specs.push(cap[1].to_string());
                }
            } else if rest_t.starts_with('"') || rest_t.contains('"') {
                for cap in quoted_re.captures_iter(rest_t) {
                    import_specs.push(cap[1].to_string());
                }
            }
        }
    }

    let mut deps = BTreeSet::new();
    for spec in import_specs {
        let stripped_mod = go_module_name
            .and_then(|m| spec.strip_prefix(m))
            .map(|s| s.trim_start_matches('/'));

        for (dir, dir_files) in go_files_by_dir {
            let matched = if let Some(rel_dir) = stripped_mod {
                dir == rel_dir
            } else {
                !dir.is_empty() && (spec == *dir || spec.ends_with(&format!("/{dir}")))
            };
            if matched {
                for f in dir_files {
                    if !f.ends_with("_test.go") {
                        deps.insert(f.clone());
                    }
                }
            }
        }
    }
    deps
}

fn parse_go_module_name(raw: &str) -> Option<String> {
    for line in raw.lines() {
        let trimmed = line.split("//").next().unwrap_or("").trim();
        if let Some(rest) = trimmed.strip_prefix("module ") {
            let name = rest.trim().trim_matches('"');
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Rust Dependency Extraction
// ---------------------------------------------------------------------------

fn extract_rust_dependencies(
    file: &IndexedFile,
    all_paths: &BTreeSet<String>,
    crate_name_to_src: &BTreeMap<String, String>,
) -> BTreeSet<String> {
    static QUAL_PATH_RE: OnceLock<Regex> = OnceLock::new();
    let qual_re = QUAL_PATH_RE.get_or_init(|| {
        Regex::new(r"\b([A-Za-z_][A-Za-z0-9_]*(?:::[A-Za-z_][A-Za-z0-9_]*)+)\b")
            .expect("valid rust path regex")
    });

    let stripped = strip_slash_line_comments(&file.content);
    let crate_src_dir = infer_rust_crate_src_dir(&file.rel_path);
    let mod_dir = rust_module_child_dir(&file.rel_path, &crate_src_dir);

    let mut raw_paths = expand_rust_use_statements(&stripped);
    for line in stripped.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("mod ") || trimmed.starts_with("pub mod ") {
            continue;
        }
        for cap in qual_re.captures_iter(line) {
            raw_paths.push(cap[1].to_string());
        }
    }

    let mut deps = BTreeSet::new();
    for raw_path in raw_paths {
        let segments: Vec<&str> = raw_path
            .split("::")
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "*" && *s != "self")
            .collect();
        if segments.is_empty() {
            continue;
        }

        let first = segments[0];
        if matches!(first, "std" | "core" | "alloc") {
            continue;
        }

        if first == "crate" {
            resolve_rust_segments_in_dir(
                &crate_src_dir,
                &segments[1..],
                all_paths,
                &mut deps,
                true,
            );
        } else if raw_path.starts_with("self::") {
            resolve_rust_segments_in_dir(&mod_dir, &segments, all_paths, &mut deps, false);
        } else if first == "super" {
            let super_count = segments.iter().take_while(|&&s| s == "super").count();
            let mut target_dir = rust_parent_module_dir(&file.rel_path, &crate_src_dir);
            for _ in 1..super_count {
                target_dir = parent_rel_dir(&target_dir);
            }
            resolve_rust_segments_in_dir(
                &target_dir,
                &segments[super_count..],
                all_paths,
                &mut deps,
                true,
            );
        } else {
            // 1. Check sibling/child module relative to current module.
            resolve_rust_segments_in_dir(&mod_dir, &segments, all_paths, &mut deps, false);
            let parent_dir = parent_rel_dir(&file.rel_path);
            resolve_rust_segments_in_dir(&parent_dir, &segments, all_paths, &mut deps, false);

            // 2. Check named workspace crate in `Cargo.toml` map.
            if let Some(target_src) = crate_name_to_src.get(first) {
                resolve_rust_segments_in_dir(
                    target_src,
                    &segments[1..],
                    all_paths,
                    &mut deps,
                    true,
                );
            } else if segments.len() >= 2 {
                // 3. Fallback for integration tests in repos without `Cargo.toml`
                //    (e.g. `use demo_app::billing::charge;` -> `src/billing.rs` + `src/lib.rs`).
                resolve_rust_segments_in_dir(
                    &crate_src_dir,
                    &segments[1..],
                    all_paths,
                    &mut deps,
                    true,
                );
            }
        }
    }

    deps
}

fn resolve_rust_segments_in_dir(
    base_dir: &str,
    segments: &[&str],
    all_paths: &BTreeSet<String>,
    deps: &mut BTreeSet<String>,
    link_root_entry: bool,
) {
    if link_root_entry {
        let lib_rs = join_rel(base_dir, "lib.rs");
        if all_paths.contains(&lib_rs) {
            deps.insert(lib_rs);
        }
        let mod_rs = join_rel(base_dir, "mod.rs");
        if all_paths.contains(&mod_rs) {
            deps.insert(mod_rs);
        }
    }

    let mut prefix = base_dir.to_string();
    for seg in segments {
        let candidate_rs = join_rel(&prefix, &format!("{seg}.rs"));
        if all_paths.contains(&candidate_rs) {
            deps.insert(candidate_rs);
        }
        let candidate_mod = join_rel(&prefix, &format!("{seg}/mod.rs"));
        if all_paths.contains(&candidate_mod) {
            deps.insert(candidate_mod);
        }
        prefix = join_rel(&prefix, seg);
    }
}

fn infer_rust_crate_src_dir(rel_path: &str) -> String {
    let parts: Vec<&str> = rel_path.split('/').collect();
    for (idx, &seg) in parts.iter().enumerate() {
        if seg == "src" || seg == "tests" || seg == "benches" || seg == "examples" {
            let crate_root = parts[..idx].join("/");
            return join_rel(&crate_root, "src");
        }
    }
    "src".to_string()
}

fn rust_module_child_dir(rel_path: &str, crate_src_dir: &str) -> String {
    let file_name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    let parent = parent_rel_dir(rel_path);
    if matches!(file_name, "lib.rs" | "main.rs" | "mod.rs") {
        if parent.is_empty() {
            crate_src_dir.to_string()
        } else {
            parent
        }
    } else {
        let stem = file_name.strip_suffix(".rs").unwrap_or(file_name);
        join_rel(&parent, stem)
    }
}

fn rust_parent_module_dir(rel_path: &str, crate_src_dir: &str) -> String {
    let file_name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    let parent = parent_rel_dir(rel_path);
    if file_name == "mod.rs" {
        parent_rel_dir(&parent)
    } else if parent.is_empty() {
        crate_src_dir.to_string()
    } else {
        parent
    }
}

fn expand_rust_use_statements(code: &str) -> Vec<String> {
    static USE_STMT_RE: OnceLock<Regex> = OnceLock::new();
    let re = USE_STMT_RE.get_or_init(|| {
        Regex::new(r"(?s)\buse\s+([^;]+);").expect("valid rust use statement regex")
    });

    let mut out = Vec::new();
    for cap in re.captures_iter(code) {
        let raw_tree = cap[1].trim().trim_start_matches("::");
        for expanded in expand_use_tree(raw_tree) {
            let cleaned = expanded
                .split(" as ")
                .next()
                .unwrap_or("")
                .trim()
                .to_string();
            if !cleaned.is_empty() {
                out.push(cleaned);
            }
        }
    }
    out
}

fn expand_use_tree(tree: &str) -> Vec<String> {
    let items = split_top_level_commas(tree);
    if items.len() > 1 {
        let mut all = Vec::new();
        for item in items {
            all.extend(expand_use_tree(item));
        }
        return all;
    }

    let trimmed = tree.trim();
    let Some(open_idx) = trimmed.find('{') else {
        return vec![trimmed.to_string()];
    };
    let Some(close_idx) = trimmed.rfind('}') else {
        return vec![trimmed.to_string()];
    };
    if close_idx <= open_idx {
        return vec![trimmed.to_string()];
    }

    let prefix = trimmed[..open_idx].trim().trim_end_matches("::");
    let inner = &trimmed[open_idx + 1..close_idx];
    let mut results = Vec::new();
    for sub in expand_use_tree(inner) {
        let sub_t = sub.trim();
        if sub_t.is_empty() || sub_t == "self" {
            if !prefix.is_empty() {
                results.push(prefix.to_string());
            }
        } else if prefix.is_empty() {
            results.push(sub_t.to_string());
        } else {
            results.push(format!("{prefix}::{sub_t}"));
        }
    }
    results
}

fn split_top_level_commas(input: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, ch) in input.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                let slice = input[start..idx].trim();
                if !slice.is_empty() {
                    parts.push(slice);
                }
                start = idx + 1;
            }
            _ => {}
        }
    }
    let tail = input[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

fn parse_cargo_package_name(raw: &str) -> Option<String> {
    let mut in_package = false;
    for line in raw.lines() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_package = trimmed == "[package]";
            continue;
        }
        if in_package {
            if let Some(rest) = trimmed.strip_prefix("name") {
                let rest = rest.trim_start();
                if let Some(val) = rest.strip_prefix('=') {
                    let unquoted = val.trim().trim_matches('"').trim_matches('\'');
                    if !unquoted.is_empty() {
                        return Some(unquoted.to_string());
                    }
                }
            }
        }
    }
    None
}
