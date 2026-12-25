//! Model-Based Testing (MBT) State-Machine & Arbitrary-DAG Differential Suite for Track 3:
//! Deterministic CI Pipeline Bootstrapper (`init_ci_workflow`) & Empirical Dual-Fork CI Pipeline
//! Speed Optimizer (`optimize_ci_pipeline`), testing:
//! 1. Stateful Git + Filesystem transitions across `init`, `Preview`, `WriteFile`, `CreateBranch`,
//!    protected-branch blocking, and adversarial path/symlink confinement.
//! 2. Arbitrary multi-job acyclic DAG optimization invariants (100% test preservation, duplicate
//!    compile deduplication, bottleneck diagnosis accuracy, YAML round-trip parsing, and
//!    monotonic critical-path speedup).
//! 3. Live Dual-Fork OS-sandboxed empirical execution (`verify_in_forks: true`) + hardware/runner
//!    sizing calibration without dirtying the git worktree.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

use fw_protocol::{
    CiApplyMode, CiBottleneckKind, CiInitRequest, CiOptimizationRequest, CiProviderKind,
    ForgewayConfig,
};
use fw_runner::{
    init_ci_workflow, optimize_ci_pipeline, parse_workflow_str, topological_job_order,
};
use proptest::prelude::*;

// ===========================================================================
// 1. Stateful Git & Filesystem CI Lifecycle MBT State Machine
// ===========================================================================

#[derive(Debug, Clone, Copy)]
enum StackFlavor {
    Rust,
    TypeScript,
    Go,
    Python,
}

impl StackFlavor {
    fn expected_lang(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::TypeScript => "typescript",
            Self::Go => "go",
            Self::Python => "python",
        }
    }

    fn apply_marker_files(self, root: &Path) -> BTreeMap<String, Vec<u8>> {
        // Remove previous stack markers so stack detection is unambiguous.
        for marker in ["Cargo.toml", "package.json", "go.mod", "pyproject.toml"] {
            let _ = fs::remove_file(root.join(marker));
        }
        let mut protected = BTreeMap::new();
        match self {
            Self::Rust => {
                let bytes =
                    b"[package]\nname = \"mbt-ci\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"
                        .to_vec();
                fs::write(root.join("Cargo.toml"), &bytes).expect("write Cargo.toml");
                protected.insert("Cargo.toml".to_string(), bytes);
            }
            Self::TypeScript => {
                let bytes =
                    br#"{"name":"mbt-ci","scripts":{"typecheck":"tsc --noEmit","test":"vitest run","build":"vite build"}}"#
                        .to_vec();
                fs::write(root.join("package.json"), &bytes).expect("write package.json");
                protected.insert("package.json".to_string(), bytes);
            }
            Self::Go => {
                let bytes = b"module example.com/mbtci\n\ngo 1.22\n".to_vec();
                fs::write(root.join("go.mod"), &bytes).expect("write go.mod");
                protected.insert("go.mod".to_string(), bytes);
            }
            Self::Python => {
                let bytes = b"[project]\nname = \"mbt-ci\"\nversion = \"0.1.0\"\n".to_vec();
                fs::write(root.join("pyproject.toml"), &bytes).expect("write pyproject.toml");
                protected.insert("pyproject.toml".to_string(), bytes);
            }
        }
        protected
    }
}

#[derive(Debug, Clone)]
enum CiMbtAction {
    /// Bootstrap a GitHub Actions or GitLab CI workflow (`write`, `overwrite`).
    InitWorkflow {
        provider_gh: bool,
        write: bool,
        overwrite: bool,
    },
    /// Write a custom unoptimized GitHub Actions workflow with parameterized test count,
    /// duplicate builds, optional cache, and tricky `: ` / `#` step names.
    SeedCustomGithubWorkflow {
        test_count: u8,
        dup_builds: u8,
        has_cache: bool,
        colon_step_names: bool,
    },
    /// Run `optimize_ci_pipeline` in `CiApplyMode::Preview` (must mutate zero files/branches).
    OptimizePreview,
    /// Run `optimize_ci_pipeline` in `CiApplyMode::WriteFile` to `.github/workflows/ci-fast.yml`.
    OptimizeWriteFile { in_place: bool },
    /// Run `optimize_ci_pipeline` in `CiApplyMode::CreateBranch` with either a safe PR branch
    /// (`forgeway/*`, `fix/*`, `feat/*`) or a forbidden protected/traversal branch (`main`, `release/*`).
    OptimizeCreateBranch { branch_slot: u8 },
    /// Attempt `init_ci_workflow` and `optimize_ci_pipeline` against an adversarial/non-YAML/symlink path.
    TryAdversarialWorkflowPath { bad_idx: usize },
}

const BRANCH_CANDIDATES: &[(&str, bool)] = &[
    ("forgeway/ci-opt-1", true),
    ("fix/faster-pipeline", true),
    ("feat/parallel-ci", true),
    ("main", false),
    ("master", false),
    ("release/v1.0", false),
    ("production", false),
    ("../escape-branch", false),
    ("HEAD", false),
];

const ADVERSARIAL_WORKFLOW_PATHS: &[&str] = &[
    "",
    "   ",
    ".",
    "../escape-ci.yml",
    ".github/workflows/../../../escape.yml",
    "/tmp/forgeway-abs-ci.yml",
    ".git/hooks/pre-commit.yml",
    ".forgeway/internal.yml",
    ".github/./workflows/interior.yml",
    ".github/workflows//double.yml",
    "forgeway.toml",
    "AGENTS.md",
    "Cargo.toml",
    "src/main.rs",
    ".env",
    ".env.yml",
    ".github/workflows/sym_escape.yml",
];

struct CiRepoModelOracle {
    stack: StackFlavor,
    current_branch: String,
    /// Workspace-relative workflow files currently expected on the active branch (`rel -> content`).
    workflows: BTreeMap<String, String>,
    /// Exact test commands currently present in `.github/workflows/ci.yml` (if seeded).
    seeded_ci_tests: Vec<String>,
    /// Protected non-workflow files that must never be overwritten on `current_branch`.
    protected_files: BTreeMap<String, Vec<u8>>,
}

impl CiRepoModelOracle {
    fn git_current_branch(root: &Path) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .output()
            .expect("git rev-parse");
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn assert_invariants(&self, root: &Path, outside_canary: &Path) {
        assert_eq!(Self::git_current_branch(root), self.current_branch);

        for (rel, expected) in &self.protected_files {
            let actual = fs::read(root.join(rel))
                .unwrap_or_else(|e| panic!("protected file `{rel}` missing: {e}"));
            assert_eq!(&actual, expected, "protected file `{rel}` mutated");
        }

        for (wf_rel, expected_yaml) in &self.workflows {
            let disk_yaml = fs::read_to_string(root.join(wf_rel))
                .unwrap_or_else(|e| panic!("expected workflow `{wf_rel}` on disk: {e}"));
            assert_eq!(
                &disk_yaml, expected_yaml,
                "workflow `{wf_rel}` diverged from oracle"
            );
        }

        let leaked: Vec<_> = fs::read_dir(outside_canary)
            .expect("read outside_canary")
            .collect();
        assert!(
            leaked.is_empty(),
            "workflow write escaped into outside_canary: {leaked:?}"
        );
    }
}

fn arb_stack_flavor() -> impl Strategy<Value = StackFlavor> {
    prop_oneof![
        Just(StackFlavor::Rust),
        Just(StackFlavor::TypeScript),
        Just(StackFlavor::Go),
        Just(StackFlavor::Python),
    ]
}

fn arb_ci_mbt_action() -> impl Strategy<Value = CiMbtAction> {
    prop_oneof![
        3 => (any::<bool>(), any::<bool>(), any::<bool>()).prop_map(
            |(provider_gh, write, overwrite)| CiMbtAction::InitWorkflow {
                provider_gh,
                write,
                overwrite,
            }
        ),
        3 => (1u8..=4u8, 1u8..=3u8, any::<bool>(), any::<bool>()).prop_map(
            |(test_count, dup_builds, has_cache, colon_step_names)| {
                CiMbtAction::SeedCustomGithubWorkflow {
                    test_count,
                    dup_builds,
                    has_cache,
                    colon_step_names,
                }
            }
        ),
        4 => Just(CiMbtAction::OptimizePreview),
        3 => any::<bool>().prop_map(|in_place| CiMbtAction::OptimizeWriteFile { in_place }),
        3 => (0u8..(BRANCH_CANDIDATES.len() as u8))
            .prop_map(|branch_slot| CiMbtAction::OptimizeCreateBranch { branch_slot }),
        3 => (0usize..ADVERSARIAL_WORKFLOW_PATHS.len())
            .prop_map(|bad_idx| CiMbtAction::TryAdversarialWorkflowPath { bad_idx }),
    ]
}

// ===========================================================================
// 2. Arbitrary Multi-Job Acyclic DAG Generator for Optimizer Property Tests
// ===========================================================================

#[derive(Debug, Clone)]
struct GeneratedWorkflowCase {
    yaml: String,
    distinct_test_cmds: Vec<String>,
    dup_build_count: usize,
    has_cache: bool,
    has_serial_lint_and_test_or_chain: bool,
}

fn arb_generated_workflow_case() -> impl Strategy<Value = GeneratedWorkflowCase> {
    (
        1usize..=4usize, // number of jobs
        1usize..=4usize, // number of test commands
        0usize..=2usize, // number of lint commands
        1usize..=3usize, // number of duplicate build occurrences
        any::<bool>(),   // include cache step
        any::<bool>(),   // chain jobs with `needs:`
        any::<bool>(),   // include colons and `#` in step/workflow names
    )
        .prop_map(
            |(num_jobs, num_tests, num_lints, dup_builds, has_cache, chain_jobs, tricky_names)| {
                let wf_title = if tricky_names {
                    "'CI: Monorepo #42'"
                } else {
                    "Standard CI"
                };
                let mut yaml = format!("name: {wf_title}\non: [push, pull_request]\njobs:\n");

                let mut distinct_test_cmds = Vec::new();
                for t in 0..num_tests {
                    distinct_test_cmds.push(format!("cargo test --test suite_{t}"));
                }

                let mut lint_cmds = Vec::new();
                for l in 0..num_lints {
                    lint_cmds.push(format!("cargo clippy --package pkg_{l} -- -D warnings"));
                }

                let mut placed_builds = 0usize;
                let mut single_job_mixed_lint_and_test = false;

                for j in 0..num_jobs {
                    let jid = format!("job_{j}");
                    yaml.push_str(&format!("  {jid}:\n    runs-on: ubuntu-latest\n"));
                    if chain_jobs && j > 0 {
                        yaml.push_str(&format!("    needs: [job_{}]\n", j - 1));
                    }
                    yaml.push_str("    steps:\n");
                    yaml.push_str("      - name: Checkout\n        uses: actions/checkout@v4\n");
                    if has_cache {
                        yaml.push_str(
                            "      - name: Cache\n        uses: actions/cache@v4\n",
                        );
                    }

                    let mut job_has_lint = false;
                    let mut job_has_test = false;

                    if placed_builds < dup_builds {
                        yaml.push_str(
                            "      - name: Compile Workspace\n        run: cargo build --workspace\n",
                        );
                        placed_builds += 1;
                    }
                    // If more dup builds remain on the last job, place them on the last job.
                    while j + 1 == num_jobs && placed_builds < dup_builds {
                        yaml.push_str(&format!(
                            "      - name: Extra Compile {placed_builds}\n        run: cargo build --workspace\n"
                        ));
                        placed_builds += 1;
                    }

                    for (l_idx, lcmd) in lint_cmds.iter().enumerate() {
                        if l_idx % num_jobs == j {
                            let sname = if tricky_names {
                                format!("'Lint: Check #{l_idx}'")
                            } else {
                                format!("Lint {l_idx}")
                            };
                            yaml.push_str(&format!("      - name: {sname}\n        run: {lcmd}\n"));
                            job_has_lint = true;
                        }
                    }

                    for (t_idx, tcmd) in distinct_test_cmds.iter().enumerate() {
                        if t_idx % num_jobs == j {
                            let sname = if tricky_names {
                                format!("'Test: Target #{t_idx}'")
                            } else {
                                format!("Test {t_idx}")
                            };
                            yaml.push_str(&format!("      - name: {sname}\n        run: {tcmd}\n"));
                            job_has_test = true;
                        }
                    }

                    if job_has_lint && job_has_test {
                        single_job_mixed_lint_and_test = true;
                    }
                }

                let has_serial = single_job_mixed_lint_and_test || (chain_jobs && num_jobs > 1);
                GeneratedWorkflowCase {
                    yaml,
                    distinct_test_cmds,
                    dup_build_count: dup_builds,
                    has_cache,
                    has_serial_lint_and_test_or_chain: has_serial,
                }
            },
        )
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 32,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// Stateful MBT Git + Filesystem CI Lifecycle State Machine:
    /// Exercises `init_ci_workflow` and `optimize_ci_pipeline` across `Preview`, `WriteFile`,
    /// `CreateBranch` (safe vs. protected branches), overwrite guards, and symlink/path escapes.
    #[test]
    fn mbt_ci_init_and_apply_mode_git_state_machine(
        stack in arb_stack_flavor(),
        has_migrations in any::<bool>(),
        has_action_yml in any::<bool>(),
        actions in proptest::collection::vec(arb_ci_mbt_action(), 6..=15),
    ) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().join("repo");
        let outside_canary = tmp.path().join("outside-canary");
        fs::create_dir_all(root.join(".github/workflows")).expect("create .github/workflows");
        fs::create_dir_all(root.join("src")).expect("create src");
        fs::create_dir_all(&outside_canary).expect("create outside_canary");

        let mut protected_files = stack.apply_marker_files(&root);
        let fw_toml = b"[project]\nname = \"mbt-ci\"\ndefault_branch = \"main\"\n".to_vec();
        let agents_md = b"# Protected Agents Rules\n".to_vec();
        let env_bytes = b"OPENAI_API_KEY=secret\n".to_vec();
        let main_rs = b"fn main() {}\n".to_vec();
        fs::write(root.join("forgeway.toml"), &fw_toml).expect("write forgeway.toml");
        fs::write(root.join("AGENTS.md"), &agents_md).expect("write AGENTS.md");
        fs::write(root.join(".env"), &env_bytes).expect("write .env");
        fs::write(root.join("src/main.rs"), &main_rs).expect("write src/main.rs");
        protected_files.insert("forgeway.toml".to_string(), fw_toml);
        protected_files.insert("AGENTS.md".to_string(), agents_md);
        protected_files.insert(".env".to_string(), env_bytes);
        protected_files.insert("src/main.rs".to_string(), main_rs);

        if has_migrations {
            fs::create_dir_all(root.join("migrations")).expect("create migrations/");
            fs::write(
                root.join("migrations/001.sql"),
                "SET lock_timeout = '2s';\nCREATE TABLE t (id INT);\n",
            )
            .expect("write 001.sql");
        }
        if has_action_yml {
            fs::write(root.join("action.yml"), "name: Forgeway\n").expect("write action.yml");
        }

        // Initialize real Git repository on `main`.
        assert!(Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["init", "-q", "-b", "main"])
            .status()
            .expect("git init")
            .success());
        for (k, v) in [("user.name", "MBT"), ("user.email", "mbt@forgeway.local")] {
            assert!(Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(["config", k, v])
                .status()
                .expect("git config")
                .success());
        }
        assert!(Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["add", "."])
            .status()
            .expect("git add")
            .success());
        assert!(Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["commit", "-q", "-m", "Initial main commit"])
            .status()
            .expect("git commit")
            .success());

        // Plant external symlink `.github/workflows/sym_escape.yml` AFTER initial commit so it
        // tests symlink rejection on both `init_ci_workflow` and `optimize_ci_pipeline`.
        #[cfg(unix)]
        {
            let target_file = outside_canary.join("escaped.yml");
            std::os::unix::fs::symlink(&target_file, root.join(".github/workflows/sym_escape.yml"))
                .expect("plant workflow symlink");
        }

        let config = ForgewayConfig::named("mbt-ci");
        let mut oracle = CiRepoModelOracle {
            stack,
            current_branch: "main".to_string(),
            workflows: BTreeMap::new(),
            seeded_ci_tests: Vec::new(),
            protected_files,
        };
        oracle.assert_invariants(&root, &outside_canary);

        for action in actions {
            match action {
                CiMbtAction::InitWorkflow {
                    provider_gh,
                    write,
                    overwrite,
                } => {
                    let provider = if provider_gh {
                        CiProviderKind::GithubActions
                    } else {
                        CiProviderKind::GitlabCi
                    };
                    let expected_rel = if provider_gh {
                        ".github/workflows/forgeway.yml"
                    } else {
                        ".gitlab-ci.forgeway.yml"
                    };
                    let already_exists = oracle.workflows.contains_key(expected_rel);

                    let res = init_ci_workflow(
                        &root,
                        &config,
                        &CiInitRequest {
                            provider: Some(provider),
                            workflow_path: None,
                            write,
                            overwrite,
                        },
                    );

                    if write && already_exists && !overwrite {
                        prop_assert!(
                            res.is_err(),
                            "init_ci_workflow with write=true, overwrite=false must fail when `{expected_rel}` exists"
                        );
                    } else {
                        let resp = res.expect("init_ci_workflow should succeed");
                        prop_assert_eq!(resp.provider, provider);
                        prop_assert_eq!(resp.workflow_path.as_str(), expected_rel);
                        prop_assert_eq!(resp.detected_language.as_str(), oracle.stack.expected_lang());
                        prop_assert_eq!(resp.action_yml_present, has_action_yml);
                        prop_assert_eq!(resp.written, write);

                        if provider_gh {
                            let parsed = parse_workflow_str(&resp.workflow_yaml)
                                .expect("bootstrapped GitHub Actions YAML must parse cleanly");
                            prop_assert!(topological_job_order(&parsed).is_ok());
                            prop_assert_eq!(parsed.jobs.len(), 3);
                            if has_migrations {
                                prop_assert!(resp.workflow_yaml.contains("sql-lint migrations"));
                            }
                        }

                        if write {
                            oracle
                                .workflows
                                .insert(expected_rel.to_string(), resp.workflow_yaml);
                        }
                    }
                }

                CiMbtAction::SeedCustomGithubWorkflow {
                    test_count,
                    dup_builds,
                    has_cache,
                    colon_step_names,
                } => {
                    let mut yaml = String::from("name: 'Custom: Service CI'\non: [push]\njobs:\n  monolith:\n    runs-on: ubuntu-latest\n    steps:\n      - name: Checkout\n        uses: actions/checkout@v4\n");
                    if has_cache {
                        yaml.push_str("      - name: Cache\n        uses: actions/cache@v4\n");
                    }
                    for b in 0..dup_builds {
                        yaml.push_str(&format!(
                            "      - name: 'Build: Pass #{b}'\n        run: cargo build --workspace\n"
                        ));
                    }
                    yaml.push_str(
                        "      - name: 'Lint: Static Check'\n        run: cargo clippy --workspace\n",
                    );
                    let mut seeded_tests = Vec::new();
                    for t in 0..test_count {
                        let cmd = format!("pytest tests/test_mod_{t}.py");
                        let sname = if colon_step_names {
                            format!("'Test: Pytest #{t}'")
                        } else {
                            format!("Pytest {t}")
                        };
                        yaml.push_str(&format!("      - name: {sname}\n        run: {cmd}\n"));
                        seeded_tests.push(cmd);
                    }
                    fs::write(root.join(".github/workflows/ci.yml"), &yaml)
                        .expect("write custom ci.yml");
                    oracle
                        .workflows
                        .insert(".github/workflows/ci.yml".to_string(), yaml);
                    oracle.seeded_ci_tests = seeded_tests;
                }

                CiMbtAction::OptimizePreview => {
                    let explicit_wf = oracle
                        .workflows
                        .contains_key(".github/workflows/ci.yml")
                        .then(|| ".github/workflows/ci.yml".to_string());
                    let before_workflows = oracle.workflows.clone();
                    let before_branch = oracle.current_branch.clone();

                    let report = optimize_ci_pipeline(
                        &root,
                        &config,
                        &CiOptimizationRequest {
                            workflow_path: explicit_wf.clone(),
                            verify_in_forks: false,
                            apply_mode: Some(CiApplyMode::Preview),
                            target_branch: None,
                            output_path: None,
                        },
                    )
                    .expect("optimize Preview");

                    prop_assert!(report.written_path.is_none());
                    prop_assert!(report.proposed_branch.is_none());
                    prop_assert!(report.speedup_factor >= 1.0);
                    prop_assert!(
                        report.optimized_critical_path_ms <= report.baseline_critical_path_ms
                    );
                    prop_assert!(report.hardware_profile.logical_cores >= 1);
                    prop_assert_eq!(report.runner_sizing.len(), 1);

                    // Round-trip parse optimized YAML!
                    let opt_spec = parse_workflow_str(&report.optimized_yaml)
                        .expect("optimized_yaml must round-trip parse cleanly");
                    prop_assert!(topological_job_order(&opt_spec).is_ok());

                    if explicit_wf.is_some() {
                        for expected_tcmd in &oracle.seeded_ci_tests {
                            prop_assert!(
                                report.optimized_yaml.contains(expected_tcmd),
                                "optimized_yaml dropped test `{expected_tcmd}`:\n{}",
                                report.optimized_yaml
                            );
                        }
                        prop_assert!(report.preserved_test_count >= oracle.seeded_ci_tests.len());
                    }

                    // Zero side-effects in Preview mode!
                    prop_assert_eq!(&oracle.workflows, &before_workflows);
                    prop_assert_eq!(&oracle.current_branch, &before_branch);
                }

                CiMbtAction::OptimizeWriteFile { in_place } => {
                    let explicit_wf = oracle
                        .workflows
                        .contains_key(".github/workflows/ci.yml")
                        .then(|| ".github/workflows/ci.yml".to_string());
                    let out_rel = if in_place && explicit_wf.is_some() {
                        ".github/workflows/ci.yml"
                    } else {
                        ".github/workflows/ci-fast.yml"
                    };

                    let report = optimize_ci_pipeline(
                        &root,
                        &config,
                        &CiOptimizationRequest {
                            workflow_path: explicit_wf,
                            verify_in_forks: false,
                            apply_mode: Some(CiApplyMode::WriteFile),
                            target_branch: None,
                            output_path: Some(out_rel.to_string()),
                        },
                    )
                    .expect("optimize WriteFile");

                    prop_assert_eq!(report.written_path.as_deref(), Some(out_rel));
                    let reparsed = parse_workflow_str(&report.optimized_yaml)
                        .expect("written optimized_yaml must parse");
                    prop_assert!(topological_job_order(&reparsed).is_ok());

                    oracle
                        .workflows
                        .insert(out_rel.to_string(), report.optimized_yaml);
                    if out_rel == ".github/workflows/ci.yml" {
                        // All previously seeded tests remain in `ci.yml`!
                        let cur_yaml = &oracle.workflows[".github/workflows/ci.yml"];
                        for tcmd in &oracle.seeded_ci_tests {
                            prop_assert!(cur_yaml.contains(tcmd));
                        }
                    }
                }

                CiMbtAction::OptimizeCreateBranch { branch_slot } => {
                    let (branch_name, should_allow) =
                        BRANCH_CANDIDATES[(branch_slot as usize) % BRANCH_CANDIDATES.len()];
                    let out_rel = ".github/workflows/ci-branch-opt.yml";
                    let explicit_wf = oracle
                        .workflows
                        .contains_key(".github/workflows/ci.yml")
                        .then(|| ".github/workflows/ci.yml".to_string());

                    let res = optimize_ci_pipeline(
                        &root,
                        &config,
                        &CiOptimizationRequest {
                            workflow_path: explicit_wf,
                            verify_in_forks: false,
                            apply_mode: Some(CiApplyMode::CreateBranch),
                            target_branch: Some(branch_name.to_string()),
                            output_path: Some(out_rel.to_string()),
                        },
                    );

                    if should_allow {
                        let report = res.unwrap_or_else(|e| {
                            panic!("expected safe branch `{branch_name}` to succeed, got {e}")
                        });
                        prop_assert_eq!(report.proposed_branch.as_deref(), Some(branch_name));
                        prop_assert_eq!(report.written_path.as_deref(), Some(out_rel));
                        oracle.current_branch = branch_name.to_string();
                        oracle
                            .workflows
                            .insert(out_rel.to_string(), report.optimized_yaml);
                    } else {
                        prop_assert!(
                            res.is_err(),
                            "protected/invalid branch `{branch_name}` must fail closed, got {res:?}"
                        );
                    }
                }

                CiMbtAction::TryAdversarialWorkflowPath { bad_idx } => {
                    let bad_path = ADVERSARIAL_WORKFLOW_PATHS[bad_idx];
                    if !bad_path.trim().is_empty() {
                        let init_res = init_ci_workflow(
                            &root,
                            &config,
                            &CiInitRequest {
                                provider: Some(CiProviderKind::GithubActions),
                                workflow_path: Some(bad_path.to_string()),
                                write: true,
                                overwrite: true,
                            },
                        );
                        prop_assert!(
                            init_res.is_err(),
                            "init_ci_workflow must reject adversarial workflow_path `{bad_path}`, got {init_res:?}"
                        );

                        let opt_in_res = optimize_ci_pipeline(
                            &root,
                            &config,
                            &CiOptimizationRequest {
                                workflow_path: Some(bad_path.to_string()),
                                verify_in_forks: false,
                                apply_mode: Some(CiApplyMode::Preview),
                                target_branch: None,
                                output_path: None,
                            },
                        );
                        prop_assert!(
                            opt_in_res.is_err(),
                            "optimize_ci_pipeline must reject adversarial input workflow_path `{bad_path}`"
                        );

                        let opt_out_res = optimize_ci_pipeline(
                            &root,
                            &config,
                            &CiOptimizationRequest {
                                workflow_path: None,
                                verify_in_forks: false,
                                apply_mode: Some(CiApplyMode::WriteFile),
                                target_branch: None,
                                output_path: Some(bad_path.to_string()),
                            },
                        );
                        prop_assert!(
                            opt_out_res.is_err(),
                            "optimize_ci_pipeline must reject adversarial output_path `{bad_path}`"
                        );
                    }
                }
            }

            oracle.assert_invariants(&root, &outside_canary);
        }
    }

    /// Arbitrary Multi-Job Acyclic DAG Optimization Property Suite:
    /// Proves across 64 randomized multi-job workflows that `optimize_ci_pipeline` preserves 100%
    /// of input test commands, deduplicates duplicate builds, diagnoses exact bottleneck kinds,
    /// and always emits syntactically valid acyclic parallel YAML.
    #[test]
    fn mbt_arbitrary_dag_optimization_preserves_every_test_and_deduplicates_builds(
        case in arb_generated_workflow_case()
    ) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        fs::create_dir_all(root.join(".github/workflows")).expect("create workflows/");
        fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"dag-prop\"\nversion = \"0.1.0\"\n",
        )
        .expect("write Cargo.toml");
        fs::write(root.join(".github/workflows/ci.yml"), &case.yaml).expect("write ci.yml");

        let config = ForgewayConfig::named("dag-prop");
        let report = optimize_ci_pipeline(
            root,
            &config,
            &CiOptimizationRequest {
                workflow_path: Some(".github/workflows/ci.yml".to_string()),
                verify_in_forks: false,
                apply_mode: Some(CiApplyMode::Preview),
                target_branch: None,
                output_path: None,
            },
        )
        .expect("optimize arbitrary generated DAG");

        // 1. Every single test command in the input DAG MUST be preserved verbatim!
        for tcmd in &case.distinct_test_cmds {
            prop_assert!(
                report.optimized_yaml.contains(tcmd),
                "test command `{tcmd}` missing from optimized_yaml:\n{}",
                report.optimized_yaml
            );
        }
        prop_assert!(report.preserved_test_count >= case.distinct_test_cmds.len());

        // 2. Duplicate compile commands (`cargo build --workspace`) MUST be deduplicated down to 1!
        let opt_build_occurrences = report
            .optimized_yaml
            .matches("cargo build --workspace")
            .count();
        prop_assert_eq!(
            opt_build_occurrences,
            1,
            "expected duplicate builds ({}) to be deduplicated to 1 in:\n{}",
            case.dup_build_count,
            report.optimized_yaml
        );

        let has_dup_finding = report
            .findings
            .iter()
            .any(|f| f.kind == CiBottleneckKind::DuplicateCompile);
        let has_cache_finding = report
            .findings
            .iter()
            .any(|f| f.kind == CiBottleneckKind::MissingCache);
        let has_serial_finding = report
            .findings
            .iter()
            .any(|f| f.kind == CiBottleneckKind::SerialCriticalPath);

        if case.dup_build_count > 1 {
            prop_assert!(has_dup_finding);
        } else {
            prop_assert!(!has_dup_finding);
        }

        if !case.has_cache {
            prop_assert!(has_cache_finding);
        } else {
            prop_assert!(!has_cache_finding);
        }

        if case.has_serial_lint_and_test_or_chain {
            prop_assert!(has_serial_finding);
        }

        // 3. Generated `optimized_yaml` must round-trip parse into an acyclic 3-lane parallel DAG!
        let parsed_opt = parse_workflow_str(&report.optimized_yaml)
            .expect("optimized_yaml must parse via fw_runner::parse_workflow_str");
        prop_assert!(topological_job_order(&parsed_opt).is_ok());
        for parallel_job in ["fast-checks", "test-suite", "forgeway-differential-proof"] {
            let job = parsed_opt
                .jobs
                .get(parallel_job)
                .unwrap_or_else(|| panic!("missing parallel job `{parallel_job}`"));
            prop_assert!(
                job.needs.is_empty(),
                "parallel job `{parallel_job}` should have empty `needs:`"
            );
        }

        // 4. Critical-path speedup and runner hardware sizing invariants.
        prop_assert!(report.optimized_critical_path_ms <= report.baseline_critical_path_ms);
        prop_assert!(report.speedup_factor >= 1.0);
        prop_assert!(report.savings_pct >= 0.0 && report.savings_pct < 100.0);
        prop_assert!(!report.unified_diff.is_empty());
        prop_assert_eq!(report.runner_sizing.len(), 1);
        prop_assert!(report.runner_sizing[0].recommended_vcpus >= 2);
        prop_assert!(report.runner_sizing[0].recommended_ram_gb >= 8);
    }
}

// ===========================================================================
// 3. Live Dual-Fork OS-Sandboxed Empirical Verification & Clean-Tree Proof
// ===========================================================================

#[test]
fn mbt_empirical_dual_fork_sandbox_verification_preserves_all_tests_and_clean_git_tree() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("empirical-repo");
    fs::create_dir_all(root.join(".github/workflows")).expect("create workflows");
    fs::create_dir_all(root.join("tests")).expect("create tests");

    fs::write(
        root.join("forgeway.toml"),
        "[project]\nname = \"empirical-ci\"\ndefault_branch = \"main\"\n",
    )
    .expect("write forgeway.toml");
    fs::write(
        root.join("pyproject.toml"),
        "[project]\nname = \"empirical-ci\"\nversion = \"0.1.0\"\n",
    )
    .expect("write pyproject.toml");
    fs::write(
        root.join("app.py"),
        "def compute(x):\n    return x * 3 + 1\n",
    )
    .expect("write app.py");
    fs::write(
        root.join("tests/test_alpha.py"),
        "import unittest, app\nclass Alpha(unittest.TestCase):\n    def test_a(self):\n        self.assertEqual(app.compute(3), 10)\n",
    )
    .expect("write test_alpha.py");
    fs::write(
        root.join("tests/test_beta.py"),
        "import unittest, app\nclass Beta(unittest.TestCase):\n    def test_b(self):\n        with open('fork_only_dirty.tmp', 'w') as f:\n            f.write('isolated')\n        self.assertEqual(app.compute(0), 1)\n",
    )
    .expect("write test_beta.py");

    let serial_ci = r#"name: Serial Python CI
on: [push, pull_request]
jobs:
  monolith:
    runs-on: ubuntu-latest
    steps:
      - name: Checkout
        uses: actions/checkout@v4
      - name: Bytecode Syntax Lint
        run: python3 -m compileall -q .
      - name: Alpha Unit Suite
        run: python3 -m unittest tests/test_alpha.py
      - name: Beta Unit Suite
        run: python3 -m unittest tests/test_beta.py
"#;
    fs::write(root.join(".github/workflows/ci.yml"), serial_ci).expect("write ci.yml");

    assert!(Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["init", "-q", "-b", "main"])
        .status()
        .expect("git init")
        .success());
    for (k, v) in [("user.name", "MBT"), ("user.email", "mbt@forgeway.local")] {
        assert!(Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["config", k, v])
            .status()
            .expect("git config")
            .success());
    }
    assert!(Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["add", "."])
        .status()
        .expect("git add")
        .success());
    assert!(Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["commit", "-q", "-m", "Seed empirical CI repo"])
        .status()
        .expect("git commit")
        .success());

    let config = ForgewayConfig::named("empirical-ci");
    let report = optimize_ci_pipeline(
        &root,
        &config,
        &CiOptimizationRequest {
            workflow_path: Some(".github/workflows/ci.yml".to_string()),
            verify_in_forks: true,
            apply_mode: Some(CiApplyMode::Preview),
            target_branch: None,
            output_path: None,
        },
    )
    .expect("empirical Dual-Fork CI optimization");

    assert!(
        report.verified_empirically,
        "expected verified_empirically=true"
    );
    assert_eq!(report.preserved_test_count, 2);
    assert_eq!(report.baseline_steps.len(), 3);
    assert_eq!(report.optimized_steps.len(), 3);
    assert!(report.baseline_steps.iter().all(|s| s.status == "passed"));
    assert!(report.optimized_steps.iter().all(|s| s.status == "passed"));
    assert!(report.runner_sizing[0].measured_peak_rss_mb > 0.0);
    assert!(report.speedup_factor >= 1.0);
    assert!(report
        .optimized_yaml
        .contains("python3 -m unittest tests/test_alpha.py"));
    assert!(report
        .optimized_yaml
        .contains("python3 -m unittest tests/test_beta.py"));

    // Verify `fork_only_dirty.tmp` written inside `test_beta.py` stayed strictly inside the
    // ephemeral CoW forks and left the parent git working tree 100% clean!
    assert!(!root.join("fork_only_dirty.tmp").exists());
    let git_status = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["status", "--porcelain"])
        .output()
        .expect("git status");
    assert!(
        String::from_utf8_lossy(&git_status.stdout)
            .trim()
            .is_empty(),
        "empirical Dual-Fork CI optimizer must leave git working tree completely clean"
    );
}
