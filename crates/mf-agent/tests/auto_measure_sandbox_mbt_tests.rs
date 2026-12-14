//! Model-Based Testing (MBT) State-Machine & Differential Property Suite for Track 1:
//! OS Sandbox Lockdown, Network-Policy Separation (`DenyAll` vs. `LoopbackOnly { port }`),
//! Shell-Free Command Grammar Validation, Environment Secret Scrubbing, and Symlink-Safe
//! Synthesized Test Archive/Export Confinement (`mf_agent::auto_measure`, `sandbox`, `executor`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant};

use mf_agent::{
    archive_synthesized_profile_tests, build_sandbox_command, build_sandbox_command_with_policy,
    default_host_sandbox_backend, export_synthesized_profile_tests,
    measure_command_in_sandbox_blocking, parse_and_validate_auto_command, resolve_export_dir,
    scrub_environment_for_agent, spawn_loopback_server_in_sandbox, tokenize_no_shell_command,
    validate_auto_command_argv, validate_bwrap_args, validate_bwrap_args_with_policy,
    validate_seatbelt_profile, validate_seatbelt_profile_with_policy, AgentError, AutoCommandKind,
    SandboxNetworkPolicy,
};
use mf_protocol::{AgentSandboxBackend, ExportProfileTestsRequest};
use proptest::prelude::*;

// ===========================================================================
// 1. Stateful Model-Based Testing (MBT): Archive, Symlink, & Export Lifecycle
// ===========================================================================

#[derive(Debug, Clone)]
enum ArchiveExportTransition {
    /// Archive a valid synthesized test file (`tests/test_slot_<f>.py`) for `prof-<p>`.
    ArchiveValidTest {
        profile_slot: u8,
        file_slot: u8,
        version_tag: u16,
    },
    /// Attempt to archive with a malformed/traversal `profile_id`.
    ArchiveInvalidProfileId { bad_id_idx: usize },
    /// Attempt to archive non-test or traversal file paths alongside or without valid tests.
    ArchiveDisallowedPaths {
        profile_slot: u8,
        bad_path_idx: usize,
    },
    /// Write or update a generated replay corpus `.makefast/replays/auto-prof-<p>.json`.
    SeedReplayCorpus { profile_slot: u8, round_seed: u16 },
    /// Plant a real Unix symlink inside the workspace pointing to `outside_canary_dir`.
    PlantEscapeSymlink { symlink_slot: u8 },
    /// Attempt to export synthesized artifacts to a candidate target directory (including `None`,
    /// nested `tests/...`, non-`tests` `qa/...`, or a directory traversing a planted symlink).
    ExportCandidate { profile_slot: u8, target_choice: u8 },
    /// Attempt to export synthesized artifacts to a hard-forbidden or protected target path.
    ExportForbiddenTarget {
        profile_slot: u8,
        forbidden_idx: usize,
    },
}

const BAD_PROFILE_IDS: &[&str] = &[
    "",
    "   ",
    "../prof-escape",
    "prof/nested",
    "prof\\win",
    "..",
    "prof..bad",
];

const DISALLOWED_AGENT_TEST_PATHS: &[&str] = &[
    "src/server.py",
    "app/main.rs",
    "../escape_test.py",
    "tests/../server.py",
    ".git/hooks/test_pre_commit.py",
    "makefast.toml",
    ".github/workflows/test_ci.yml",
];

const SYMLINK_CANDIDATES: &[&str] = &[
    "tests/sym_escape_a",
    "qa/sym_escape_b",
    "e2e/nested/sym_escape_c",
];

const FORBIDDEN_EXPORT_TARGETS: &[&str] = &[
    "",
    "   ",
    ".",
    "./",
    "..",
    "../outside-export",
    "tests/../../outside-export",
    "/tmp/makefast-abs-export",
    ".git",
    ".git/hooks",
    ".github",
    ".github/workflows",
    ".makefast",
    ".makefast/signing",
    ".makefast/signing.key",
    ".makefast/state",
    ".makefast/forks",
    ".env",
    ".env.production",
    "makefast.toml",
    "AGENTS.md",
    "CLAUDE.md",
    "README.md",
    "tests/./interior_dot",
    "tests\\backslash",
];

/// Formal reference state-machine oracle tracking archived tests, replay corpora, planted symlinks,
/// and immutable protected repository files.
struct ArchiveExportModelOracle {
    /// `profile_id -> (archived_rel_path -> content_bytes)`
    archived_tests: BTreeMap<String, BTreeMap<String, Vec<u8>>>,
    /// `profile_id -> corpus_bytes`
    corpora: BTreeMap<String, Vec<u8>>,
    /// Relative workspace paths that have been turned into external symlinks.
    planted_symlinks: BTreeSet<String>,
    /// Immutable snapshots of protected repo files (`rel_path -> initial_bytes`).
    protected_files: BTreeMap<String, Vec<u8>>,
}

impl ArchiveExportModelOracle {
    fn new(root_dir: &Path) -> Self {
        let initial_protected = [
            (
                ".git/config",
                b"[core]\n\trepositoryformatversion = 0\n".as_slice(),
            ),
            (
                "makefast.toml",
                b"[project]\nname = \"mbt-svc\"\n".as_slice(),
            ),
            ("AGENTS.md", b"# Protected Agent Rules\n".as_slice()),
            ("README.md", b"# Protected Readme\n".as_slice()),
            (".env", b"SECRET_API_TOKEN=do-not-touch\n".as_slice()),
            (
                ".github/workflows/ci.yml",
                b"name: CI\non: [push]\n".as_slice(),
            ),
            (
                ".makefast/signing.key",
                b"ed25519-private-seed-placeholder".as_slice(),
            ),
        ];

        let mut protected_files = BTreeMap::new();
        for (rel, bytes) in initial_protected {
            let full = root_dir.join(rel);
            if let Some(p) = full.parent() {
                fs::create_dir_all(p).expect("create protected parent");
            }
            fs::write(&full, bytes).expect("seed protected file");
            protected_files.insert(rel.to_string(), bytes.to_vec());
        }

        Self {
            archived_tests: BTreeMap::new(),
            corpora: BTreeMap::new(),
            planted_symlinks: BTreeSet::new(),
            protected_files,
        }
    }

    fn profile_id(slot: u8) -> String {
        format!("prof-mbt-{}", slot % 4)
    }

    fn target_dir_for_choice(choice: u8) -> Option<&'static str> {
        match choice % 7 {
            0 => None, // defaults to "tests/makefast"
            1 => Some("tests/makefast"),
            2 => Some("./tests/promoted"),
            3 => Some("qa/verified_suite"),
            4 => Some("tests/sym_escape_a/sub"),
            5 => Some("qa/sym_escape_b"),
            _ => Some("e2e/nested/sym_escape_c/deep"),
        }
    }

    fn normalize_target(target_opt: Option<&str>) -> String {
        let raw = target_opt
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("tests/makefast");
        raw.trim_start_matches("./")
            .trim_end_matches('/')
            .to_string()
    }

    fn traverses_planted_symlink(&self, norm_target: &str) -> bool {
        self.planted_symlinks
            .iter()
            .any(|sym| norm_target == sym || norm_target.starts_with(&format!("{sym}/")))
    }

    fn has_any_artifacts(&self, profile_id: &str) -> bool {
        let has_tests = self
            .archived_tests
            .get(profile_id)
            .is_some_and(|m| !m.is_empty());
        let has_corpus = self.corpora.contains_key(profile_id);
        has_tests || has_corpus
    }

    fn expected_exported_files(
        &self,
        profile_id: &str,
        norm_target: &str,
    ) -> BTreeMap<String, Vec<u8>> {
        let mut out = BTreeMap::new();
        let target_has_tests_seg = Path::new(norm_target)
            .components()
            .any(|c| c.as_os_str() == "tests");
        if let Some(files) = self.archived_tests.get(profile_id) {
            for (rel, bytes) in files {
                let rel_path = Path::new(rel);
                let stripped = if target_has_tests_seg {
                    rel_path.strip_prefix("tests").unwrap_or(rel_path)
                } else {
                    rel_path
                };
                let dst_rel = format!(
                    "{}/{}",
                    norm_target,
                    stripped.to_string_lossy().replace('\\', "/")
                );
                out.insert(dst_rel, bytes.clone());
            }
        }
        out
    }

    fn assert_global_invariants(&self, root_dir: &Path, outside_canary_dir: &Path) {
        // Invariant 1: Protected files must never be mutated, deleted, or replaced.
        for (rel, expected_bytes) in &self.protected_files {
            let full = root_dir.join(rel);
            let meta = fs::symlink_metadata(&full)
                .unwrap_or_else(|e| panic!("protected file `{rel}` disappeared: {e}"));
            assert!(
                meta.file_type().is_file(),
                "protected path `{rel}` must remain a regular file"
            );
            let actual = fs::read(&full).expect("read protected file");
            assert_eq!(
                &actual, expected_bytes,
                "protected file `{rel}` mutated during state-machine run"
            );
        }

        // Invariant 2: External symlink canary directory must remain completely empty.
        let escaped_entries: Vec<_> = fs::read_dir(outside_canary_dir)
            .expect("read outside_canary_dir")
            .collect();
        assert!(
            escaped_entries.is_empty(),
            "symlink/traversal escape wrote into outside_canary_dir: {escaped_entries:?}"
        );
    }
}

fn arb_archive_export_transition() -> impl Strategy<Value = ArchiveExportTransition> {
    prop_oneof![
        4 => (0u8..4, 0u8..4, any::<u16>()).prop_map(
            |(profile_slot, file_slot, version_tag)| ArchiveExportTransition::ArchiveValidTest {
                profile_slot,
                file_slot,
                version_tag,
            }
        ),
        1 => (0usize..BAD_PROFILE_IDS.len()).prop_map(|bad_id_idx| {
            ArchiveExportTransition::ArchiveInvalidProfileId { bad_id_idx }
        }),
        2 => (0u8..4, 0usize..DISALLOWED_AGENT_TEST_PATHS.len()).prop_map(
            |(profile_slot, bad_path_idx)| ArchiveExportTransition::ArchiveDisallowedPaths {
                profile_slot,
                bad_path_idx,
            }
        ),
        3 => (0u8..4, any::<u16>()).prop_map(|(profile_slot, round_seed)| {
            ArchiveExportTransition::SeedReplayCorpus {
                profile_slot,
                round_seed,
            }
        }),
        2 => (0u8..3).prop_map(|symlink_slot| ArchiveExportTransition::PlantEscapeSymlink {
            symlink_slot,
        }),
        5 => (0u8..4, 0u8..7).prop_map(|(profile_slot, target_choice)| {
            ArchiveExportTransition::ExportCandidate {
                profile_slot,
                target_choice,
            }
        }),
        3 => (0u8..4, 0usize..FORBIDDEN_EXPORT_TARGETS.len()).prop_map(
            |(profile_slot, forbidden_idx)| ArchiveExportTransition::ExportForbiddenTarget {
                profile_slot,
                forbidden_idx,
            }
        ),
    ]
}

// ===========================================================================
// 2. Command Tokenizer & Auto-Command Validator Grammar MBT Strategies
// ===========================================================================

#[derive(Debug, Clone)]
enum ValidCommandTemplate {
    CargoBuild,
    CargoTestTarget(String),
    PytestModule(String),
    UnittestModule(String),
    PythonServerModule(u16),
    NodeTestRunner(String),
    GoTestAll,
    CompiledRelativeServer(String),
}

impl ValidCommandTemplate {
    fn render_and_expected_validity(&self, kind: AutoCommandKind) -> (String, Vec<String>, bool) {
        match self {
            Self::CargoBuild => (
                "cargo build --workspace".to_string(),
                vec![
                    "cargo".to_string(),
                    "build".to_string(),
                    "--workspace".to_string(),
                ],
                true,
            ),
            Self::CargoTestTarget(name) => (
                format!("cargo test --test {name}"),
                vec![
                    "cargo".to_string(),
                    "test".to_string(),
                    "--test".to_string(),
                    name.clone(),
                ],
                true,
            ),
            Self::PytestModule(stem) => {
                let path = format!("tests/test_{stem}.py");
                (
                    format!("python3 -m pytest {path}"),
                    vec![
                        "python3".to_string(),
                        "-m".to_string(),
                        "pytest".to_string(),
                        path,
                    ],
                    kind == AutoCommandKind::Test,
                )
            }
            Self::UnittestModule(stem) => {
                let path = format!("tests/test_{stem}.py");
                (
                    format!("python3 -m unittest {path}"),
                    vec![
                        "python3".to_string(),
                        "-m".to_string(),
                        "unittest".to_string(),
                        path,
                    ],
                    kind == AutoCommandKind::Test,
                )
            }
            Self::PythonServerModule(port) => (
                format!("python3 -m http.server {port}"),
                vec![
                    "python3".to_string(),
                    "-m".to_string(),
                    "http.server".to_string(),
                    port.to_string(),
                ],
                kind == AutoCommandKind::StartServer,
            ),
            Self::NodeTestRunner(stem) => {
                let path = format!("tests/{stem}.test.mjs");
                (
                    format!("node --test {path}"),
                    vec!["node".to_string(), "--test".to_string(), path],
                    kind == AutoCommandKind::Test,
                )
            }
            Self::GoTestAll => (
                "go test ./...".to_string(),
                vec!["go".to_string(), "test".to_string(), "./...".to_string()],
                true,
            ),
            Self::CompiledRelativeServer(bin_name) => {
                let exe = format!("./{bin_name}");
                (
                    format!("{exe} --serve"),
                    vec![exe, "--serve".to_string()],
                    kind == AutoCommandKind::StartServer,
                )
            }
        }
    }
}

fn arb_ident() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9_]{1,10}"
}

fn arb_command_kind() -> impl Strategy<Value = AutoCommandKind> {
    prop_oneof![
        Just(AutoCommandKind::Build),
        Just(AutoCommandKind::Test),
        Just(AutoCommandKind::StartServer),
    ]
}

fn arb_valid_command_template() -> impl Strategy<Value = ValidCommandTemplate> {
    prop_oneof![
        Just(ValidCommandTemplate::CargoBuild),
        arb_ident().prop_map(ValidCommandTemplate::CargoTestTarget),
        arb_ident().prop_map(ValidCommandTemplate::PytestModule),
        arb_ident().prop_map(ValidCommandTemplate::UnittestModule),
        (3000u16..9999u16).prop_map(ValidCommandTemplate::PythonServerModule),
        arb_ident().prop_map(ValidCommandTemplate::NodeTestRunner),
        Just(ValidCommandTemplate::GoTestAll),
        arb_ident().prop_map(ValidCommandTemplate::CompiledRelativeServer),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 64,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// Stateful MBT state-machine suite: runs randomized sequences of 8..24 archive, corpus,
    /// symlink-planting, valid-export, and adversarial-export transitions against a real temp
    /// repository and checks exact equivalence with `ArchiveExportModelOracle` after EVERY step.
    #[test]
    fn mbt_synthesized_test_archive_export_and_symlink_confinement_state_machine(
        transitions in proptest::collection::vec(arb_archive_export_transition(), 8..=24)
    ) {
        let tmp = tempfile::tempdir().expect("tempdir");
        // Nest `root_dir` under a parent containing `tests` in its path to continuously verify
        // that `export_synthesized_profile_tests` only strips `tests/` based on workspace-relative
        // target components, never host ancestor directory names.
        let root_dir = tmp.path().join("host-tests-parent").join("repo");
        let outside_canary_dir = tmp.path().join("outside-canary");
        fs::create_dir_all(&root_dir).expect("create root_dir");
        fs::create_dir_all(&outside_canary_dir).expect("create outside_canary_dir");
        let state_dir = root_dir.join(".makefast");
        fs::create_dir_all(&state_dir).expect("create state_dir");

        let mut oracle = ArchiveExportModelOracle::new(&root_dir);
        oracle.assert_global_invariants(&root_dir, &outside_canary_dir);

        for step in transitions {
            match step {
                ArchiveExportTransition::ArchiveValidTest {
                    profile_slot,
                    file_slot,
                    version_tag,
                } => {
                    let pid = ArchiveExportModelOracle::profile_id(profile_slot);
                    let rel_path = if file_slot % 2 == 0 {
                        format!("tests/test_auto_slot_{file_slot}.py")
                    } else {
                        format!("tests/sub/test_nested_slot_{file_slot}.py")
                    };
                    let body = format!(
                        "import unittest\nclass T{file_slot}(unittest.TestCase):\n    def test_v(self):\n        self.assertEqual({version_tag}, {version_tag})\n"
                    )
                    .into_bytes();

                    archive_synthesized_profile_tests(
                        &state_dir,
                        &pid,
                        &[(rel_path.clone(), body.clone())],
                    )
                    .expect("archive valid test");

                    oracle
                        .archived_tests
                        .entry(pid.clone())
                        .or_default()
                        .insert(rel_path.clone(), body.clone());

                    let archived_disk = state_dir
                        .join("profiles")
                        .join(&pid)
                        .join("synthesized-tests")
                        .join(&rel_path);
                    prop_assert_eq!(
                        fs::read(&archived_disk).expect("archived bytes on disk"),
                        body
                    );
                }

                ArchiveExportTransition::ArchiveInvalidProfileId { bad_id_idx } => {
                    let bad_id = BAD_PROFILE_IDS[bad_id_idx];
                    let res = archive_synthesized_profile_tests(
                        &state_dir,
                        bad_id,
                        &[(
                            "tests/test_should_not_exist.py".to_string(),
                            b"assert True\n".to_vec(),
                        )],
                    );
                    prop_assert!(
                        matches!(res, Err(AgentError::ForbiddenWriteBoundary(_))),
                        "expected ForbiddenWriteBoundary for bad profile_id `{bad_id:?}`, got {res:?}"
                    );
                }

                ArchiveExportTransition::ArchiveDisallowedPaths {
                    profile_slot,
                    bad_path_idx,
                } => {
                    let pid = ArchiveExportModelOracle::profile_id(profile_slot);
                    let bad_rel = DISALLOWED_AGENT_TEST_PATHS[bad_path_idx];
                    archive_synthesized_profile_tests(
                        &state_dir,
                        &pid,
                        &[(bad_rel.to_string(), b"malicious payload".to_vec())],
                    )
                    .expect("archive call filters disallowed file entries safely");

                    let maybe_escaped = state_dir
                        .join("profiles")
                        .join(&pid)
                        .join("synthesized-tests")
                        .join(bad_rel);
                    prop_assert!(
                        !maybe_escaped.exists() || oracle.protected_files.contains_key(bad_rel),
                        "disallowed path `{bad_rel}` must never be archived into `{}`",
                        maybe_escaped.display()
                    );
                }

                ArchiveExportTransition::SeedReplayCorpus {
                    profile_slot,
                    round_seed,
                } => {
                    let pid = ArchiveExportModelOracle::profile_id(profile_slot);
                    let replays_dir = state_dir.join("replays");
                    fs::create_dir_all(&replays_dir).expect("create replays_dir");
                    let payload = format!(
                        "{{\"service_name\":\"mbt-svc\",\"seed\":{round_seed},\"exchanges\":[]}}"
                    )
                    .into_bytes();
                    fs::write(replays_dir.join(format!("auto-{pid}.json")), &payload)
                        .expect("seed replay corpus");
                    oracle.corpora.insert(pid, payload);
                }

                ArchiveExportTransition::PlantEscapeSymlink { symlink_slot } => {
                    #[cfg(unix)]
                    {
                        let sym_rel = SYMLINK_CANDIDATES[(symlink_slot as usize) % SYMLINK_CANDIDATES.len()];
                        let sym_full = root_dir.join(sym_rel);
                        if fs::symlink_metadata(&sym_full).is_err() {
                            if let Some(parent) = sym_full.parent() {
                                fs::create_dir_all(parent).expect("create symlink parent");
                            }
                            std::os::unix::fs::symlink(&outside_canary_dir, &sym_full)
                                .expect("plant external symlink");
                            oracle.planted_symlinks.insert(sym_rel.to_string());
                        }
                    }
                }

                ArchiveExportTransition::ExportCandidate {
                    profile_slot,
                    target_choice,
                } => {
                    let pid = ArchiveExportModelOracle::profile_id(profile_slot);
                    let target_opt = ArchiveExportModelOracle::target_dir_for_choice(target_choice);
                    let norm_target = ArchiveExportModelOracle::normalize_target(target_opt);

                    let req = ExportProfileTestsRequest {
                        profile_id: pid.clone(),
                        target_dir: target_opt.map(str::to_string),
                    };
                    let res = export_synthesized_profile_tests(&root_dir, &state_dir, &req);

                    if oracle.traverses_planted_symlink(&norm_target) {
                        prop_assert!(
                            matches!(res, Err(AgentError::ForbiddenWriteBoundary(_))),
                            "export traversing planted symlink `{norm_target}` must fail closed, got {res:?}"
                        );
                    } else if !oracle.has_any_artifacts(&pid) {
                        prop_assert!(
                            res.is_err(),
                            "export for empty profile `{pid}` must fail cleanly, got {res:?}"
                        );
                    } else {
                        let resp = res.unwrap_or_else(|e| {
                            panic!("expected valid export for `{pid}` -> `{norm_target}`, got {e}")
                        });
                        prop_assert_eq!(&resp.profile_id, &pid);
                        prop_assert_eq!(&resp.target_dir, &norm_target);

                        let expected_map = oracle.expected_exported_files(&pid, &norm_target);
                        let expected_paths: Vec<String> = expected_map.keys().cloned().collect();
                        prop_assert_eq!(&resp.exported_files, &expected_paths);

                        for (exp_rel, exp_bytes) in &expected_map {
                            let disk_bytes = fs::read(root_dir.join(exp_rel))
                                .expect("read exported test file");
                            prop_assert_eq!(&disk_bytes, exp_bytes);
                        }

                        if let Some(expected_corpus) = oracle.corpora.get(&pid) {
                            let expected_corpus_rel = format!("{norm_target}/auto-{pid}.json");
                            prop_assert_eq!(
                                resp.exported_corpus_path.as_deref(),
                                Some(expected_corpus_rel.as_str())
                            );
                            let disk_corpus = fs::read(root_dir.join(&expected_corpus_rel))
                                .expect("read exported replay corpus");
                            prop_assert_eq!(&disk_corpus, expected_corpus);
                        } else {
                            prop_assert!(resp.exported_corpus_path.is_none());
                        }

                        // Idempotency transition check: repeating the exact export yields the
                        // exact same response without duplicating paths or corrupting bytes.
                        let resp_repeat =
                            export_synthesized_profile_tests(&root_dir, &state_dir, &req)
                                .expect("idempotent re-export");
                        prop_assert_eq!(resp_repeat, resp);
                    }
                }

                ArchiveExportTransition::ExportForbiddenTarget {
                    profile_slot,
                    forbidden_idx,
                } => {
                    let pid = ArchiveExportModelOracle::profile_id(profile_slot);
                    let bad_target = FORBIDDEN_EXPORT_TARGETS[forbidden_idx];

                    if !bad_target.trim().is_empty() {
                        let resolved = resolve_export_dir(&root_dir, bad_target);
                        prop_assert!(
                            matches!(resolved, Err(AgentError::ForbiddenWriteBoundary(_))),
                            "resolve_export_dir must reject `{bad_target}`, got {resolved:?}"
                        );
                    }

                    // Note: `export_synthesized_profile_tests` treats empty/whitespace `target_dir`
                    // as default `"tests/makefast"`, so only test non-empty forbidden targets there.
                    if !bad_target.trim().is_empty() {
                        let req = ExportProfileTestsRequest {
                            profile_id: pid,
                            target_dir: Some(bad_target.to_string()),
                        };
                        let res = export_synthesized_profile_tests(&root_dir, &state_dir, &req);
                        prop_assert!(
                            matches!(res, Err(AgentError::ForbiddenWriteBoundary(_))),
                            "export to forbidden target `{bad_target}` must return ForbiddenWriteBoundary, got {res:?}"
                        );
                    }
                }
            }

            oracle.assert_global_invariants(&root_dir, &outside_canary_dir);
        }
    }

    /// Command Grammar & Inline-Env MBT Oracle: tests valid command templates across all 3
    /// `AutoCommandKind` modes, safe vs. forbidden inline `KEY=VAL` assignments, shell metacharacter
    /// injections (even inside quotes), unterminated quotes, and symlinked server binaries.
    #[test]
    fn mbt_command_tokenizer_and_validator_grammar_oracle(
        tmpl in arb_valid_command_template(),
        kind in arb_command_kind(),
        maybe_port in proptest::option::of(1024u16..65535u16),
        maybe_py_path in proptest::option::of("[a-zA-Z0-9_./]{1,16}"),
        bad_env_key in prop_oneof![
            Just("AWS_SECRET_ACCESS_KEY"),
            Just("OPENAI_API_KEY"),
            Just("GITHUB_TOKEN"),
            Just("LD_PRELOAD"),
            Just("DYLD_INSERT_LIBRARIES"),
            Just("BASH_ENV"),
            Just("PATH"),
        ],
        metachar in prop_oneof![
            Just(';'),
            Just('|'),
            Just('&'),
            Just('`'),
            Just('$'),
            Just('>'),
            Just('<'),
            Just('\n'),
        ],
    ) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let fork_dir = tmp.path();

        let (base_cmd, expected_argv, expected_valid) = tmpl.render_and_expected_validity(kind);

        // 1. Base template with optional safe inline env assignments (`PORT=`, `PYTHONPATH=`).
        let mut prefix_parts = Vec::new();
        let mut expected_env = BTreeMap::new();
        if let Some(p) = maybe_port {
            prefix_parts.push(format!("PORT={p}"));
            expected_env.insert("PORT".to_string(), p.to_string());
        }
        if let Some(ref pyp) = maybe_py_path {
            prefix_parts.push(format!("PYTHONPATH=\"{pyp}\""));
            expected_env.insert("PYTHONPATH".to_string(), pyp.clone());
        }
        let full_cmd = if prefix_parts.is_empty() {
            base_cmd.clone()
        } else {
            format!("{} {base_cmd}", prefix_parts.join(" "))
        };

        let parsed = parse_and_validate_auto_command(&full_cmd, kind, Some(fork_dir));
        if expected_valid {
            let (argv, env_map) = parsed.unwrap_or_else(|e| {
                panic!("expected `{full_cmd}` to be valid for {kind:?}, got {e}")
            });
            prop_assert_eq!(&argv, &expected_argv);
            prop_assert_eq!(&env_map, &expected_env);
        } else {
            prop_assert!(
                parsed.is_err(),
                "expected `{full_cmd}` to be rejected for {kind:?}, got {parsed:?}"
            );
        }

        // 2. Mutation: Disallowed inline env assignment must ALWAYS fail closed.
        let bad_env_cmd = format!("{bad_env_key}=injected {base_cmd}");
        let bad_env_res = parse_and_validate_auto_command(&bad_env_cmd, kind, Some(fork_dir));
        prop_assert!(
            matches!(bad_env_res, Err(AgentError::ForbiddenWriteBoundary(_))),
            "disallowed env `{bad_env_cmd}` must be blocked, got {bad_env_res:?}"
        );

        // 3. Mutation: Shell metacharacters must ALWAYS fail closed (both bare and inside quotes).
        let bare_meta_cmd = format!("{base_cmd} {metachar} id");
        prop_assert!(matches!(
            tokenize_no_shell_command(&bare_meta_cmd),
            Err(AgentError::ForbiddenWriteBoundary(_))
        ));
        let quoted_meta_cmd = format!("{base_cmd} 'safe{metachar}inside'");
        prop_assert!(matches!(
            tokenize_no_shell_command(&quoted_meta_cmd),
            Err(AgentError::ForbiddenWriteBoundary(_))
        ));

        // 4. Mutation: Unterminated quote must fail closed with `InvalidSandboxCommand`.
        let unclosed_cmd = format!("{base_cmd} \"unterminated");
        prop_assert!(matches!(
            tokenize_no_shell_command(&unclosed_cmd),
            Err(AgentError::InvalidSandboxCommand(_))
        ));

        // 5. Mutation: Symlinked `./server_bin` in `fork_dir` must be rejected even in `StartServer`.
        #[cfg(unix)]
        if let ValidCommandTemplate::CompiledRelativeServer(ref bin_name) = tmpl {
            let outside_bin = tmp.path().join("outside-target-bin");
            fs::write(&outside_bin, b"#!/bin/sh\n").expect("write target");
            let sym_bin = fork_dir.join(bin_name);
            let _ = fs::remove_file(&sym_bin);
            std::os::unix::fs::symlink(&outside_bin, &sym_bin).expect("plant symlink binary");
            let sym_res = validate_auto_command_argv(
                &[format!("./{bin_name}")],
                AutoCommandKind::StartServer,
                Some(fork_dir),
            );
            prop_assert!(
                matches!(sym_res, Err(AgentError::ForbiddenWriteBoundary(_))),
                "symlinked relative server binary must fail closed, got {sym_res:?}"
            );
        }
    }

    /// Differential Sandbox Policy & Secret-Scrubbing Matrix across `MacosSeatbelt` and
    /// `LinuxBubblewrap` for `DenyAll` vs. `LoopbackOnly { port }`.
    #[test]
    fn mbt_differential_sandbox_network_policy_matrix(
        port in 1024u16..=65533u16,
        aws_secret in "[A-Za-z0-9+/]{24}",
        api_key in "[A-Za-z0-9_-]{24}",
        gh_tok in "[A-Za-z0-9]{24}",
        safe_jobs in 1u8..=16u8,
    ) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let worktree = tmp.path().join("fork-wt");
        fs::create_dir_all(worktree.join(".git")).expect("create worktree .git");
        let canonical_wt = fs::canonicalize(&worktree)
            .expect("canonicalize wt")
            .display()
            .to_string();

        let mut dirty_env = BTreeMap::new();
        dirty_env.insert("AWS_SECRET_ACCESS_KEY".to_string(), aws_secret.clone());
        dirty_env.insert("OPENAI_API_KEY".to_string(), api_key.clone());
        dirty_env.insert("GITHUB_TOKEN".to_string(), gh_tok.clone());
        dirty_env.insert("DATABASE_URL".to_string(), "postgres://root:pw@db/prod".to_string());
        dirty_env.insert("CARGO_BUILD_JOBS".to_string(), safe_jobs.to_string());
        dirty_env.insert("PATH".to_string(), "/usr/bin:/bin".to_string());

        let cmd = vec!["cargo".to_string(), "test".to_string()];
        let other_port = if port == 65533 { 1025 } else { port + 1 };

        for backend in [
            AgentSandboxBackend::MacosSeatbelt,
            AgentSandboxBackend::LinuxBubblewrap,
        ] {
            let deny_default =
                build_sandbox_command(backend, &worktree, &cmd, &dirty_env).expect("deny default");
            let deny_explicit = build_sandbox_command_with_policy(
                backend,
                &worktree,
                &cmd,
                &dirty_env,
                SandboxNetworkPolicy::DenyAll,
            )
            .expect("deny explicit");
            let loopback_plan = build_sandbox_command_with_policy(
                backend,
                &worktree,
                &cmd,
                &dirty_env,
                SandboxNetworkPolicy::LoopbackOnly { port },
            )
            .expect("loopback plan");

            // Each sandbox plan allocates its own unique CSPRNG private `TMPDIR` (`mf-sandbox-<hex>`)
            // so concurrent runs never share `/tmp`; modulo that private temp path, `build_sandbox_command`
            // must equal explicit `DenyAll` bit-for-bit.
            let tmp_default = deny_default
                .env
                .get("TMPDIR")
                .cloned()
                .expect("private TMPDIR in deny_default");
            let tmp_explicit = deny_explicit
                .env
                .get("TMPDIR")
                .cloned()
                .expect("private TMPDIR in deny_explicit");
            if backend == AgentSandboxBackend::MacosSeatbelt {
                prop_assert_ne!(&tmp_default, &tmp_explicit);
                prop_assert_eq!(deny_default.env.get("HOME"), Some(&tmp_default));
                prop_assert_eq!(deny_explicit.env.get("HOME"), Some(&tmp_explicit));
            } else {
                prop_assert_eq!(&tmp_default, "/tmp");
                prop_assert_eq!(&tmp_explicit, "/tmp");
            }

            let norm_default_args: Vec<String> = deny_default
                .args
                .iter()
                .map(|a| a.replace(&tmp_default, "<PRIVATE_TMP>"))
                .collect();
            let norm_explicit_args: Vec<String> = deny_explicit
                .args
                .iter()
                .map(|a| a.replace(&tmp_explicit, "<PRIVATE_TMP>"))
                .collect();
            prop_assert_eq!(&norm_default_args, &norm_explicit_args);

            let mut norm_default_env = deny_default.env.clone();
            let mut norm_explicit_env = deny_explicit.env.clone();
            for k in ["TMPDIR", "TMP", "TEMP", "HOME"] {
                norm_default_env.remove(k);
                norm_explicit_env.remove(k);
            }
            prop_assert_eq!(&norm_default_env, &norm_explicit_env);
            prop_assert!(deny_default.network_denied);
            prop_assert!(!loopback_plan.network_denied);

            // Zero secret leakage across BOTH policies.
            let expected_jobs = safe_jobs.to_string();
            for plan in [&deny_default, &loopback_plan] {
                prop_assert!(!plan.env.contains_key("AWS_SECRET_ACCESS_KEY"));
                prop_assert!(!plan.env.contains_key("OPENAI_API_KEY"));
                prop_assert!(!plan.env.contains_key("GITHUB_TOKEN"));
                prop_assert!(!plan.env.contains_key("DATABASE_URL"));
                prop_assert_eq!(
                    plan.env.get("CARGO_BUILD_JOBS").map(String::as_str),
                    Some(expected_jobs.as_str())
                );
                let joined_args = plan.args.join(" ");
                prop_assert!(!joined_args.contains(&aws_secret));
                prop_assert!(!joined_args.contains(&api_key));
                prop_assert!(!joined_args.contains(&gh_tok));
            }

            let allow_port_policy = SandboxNetworkPolicy::LoopbackOnly { port };
            let other_port_policy = SandboxNetworkPolicy::LoopbackOnly { port: other_port };

            match backend {
                AgentSandboxBackend::MacosSeatbelt => {
                    let deny_sbpl = &deny_default.args[1];
                    let loop_sbpl = &loopback_plan.args[1];

                    prop_assert!(validate_seatbelt_profile(deny_sbpl, &canonical_wt).is_ok());
                    prop_assert!(validate_seatbelt_profile_with_policy(
                        deny_sbpl,
                        &canonical_wt,
                        SandboxNetworkPolicy::DenyAll
                    )
                    .is_ok());

                    // Strict `DenyAll` validator MUST reject `LoopbackOnly` profiles!
                    prop_assert!(validate_seatbelt_profile(loop_sbpl, &canonical_wt).is_err());
                    prop_assert!(validate_seatbelt_profile_with_policy(
                        loop_sbpl,
                        &canonical_wt,
                        SandboxNetworkPolicy::DenyAll
                    )
                    .is_err());

                    // Exact-port `LoopbackOnly { port }` validator MUST accept `port` and reject `other_port`!
                    prop_assert!(validate_seatbelt_profile_with_policy(
                        loop_sbpl,
                        &canonical_wt,
                        allow_port_policy
                    )
                    .is_ok());
                    prop_assert!(validate_seatbelt_profile_with_policy(
                        loop_sbpl,
                        &canonical_wt,
                        other_port_policy
                    )
                    .is_err());
                }
                AgentSandboxBackend::LinuxBubblewrap => {
                    prop_assert!(deny_default.args.iter().any(|a| a == "--unshare-net"));
                    prop_assert!(!loopback_plan.args.iter().any(|a| a == "--unshare-net"));

                    prop_assert!(validate_bwrap_args(&deny_default.args, &canonical_wt).is_ok());
                    // Strict `DenyAll` validator MUST reject `LoopbackOnly` bwrap args missing `--unshare-net`!
                    prop_assert!(validate_bwrap_args(&loopback_plan.args, &canonical_wt).is_err());
                    prop_assert!(validate_bwrap_args_with_policy(
                        &loopback_plan.args,
                        &canonical_wt,
                        allow_port_policy
                    )
                    .is_ok());
                }
                AgentSandboxBackend::MicroVm => unreachable!(),
            }
        }
    }
}

// ===========================================================================
// 3. Live OS Kernel Sandbox State-Transition Test (`Seatbelt` / `bubblewrap`)
// ===========================================================================

#[test]
fn mbt_live_kernel_sandbox_deny_all_and_exact_port_loopback_transitions() {
    let backend = default_host_sandbox_backend();
    let tmp = tempfile::tempdir().expect("tempdir");
    let outside_probe = tmp.path().join("outside_escape.txt");
    let fork_dir = tmp.path().join("fork-repo");
    fs::create_dir_all(fork_dir.join(".git")).expect("create .git");
    fs::create_dir_all(fork_dir.join("tests")).expect("create tests/");
    fs::write(fork_dir.join(".git/config"), "[core]\n").expect("seed .git/config");

    // Open a real host loopback TCP listener so `DenyAll` proves the kernel blocks even 127.0.0.1!
    let host_listener = TcpListener::bind("127.0.0.1:0").expect("bind host listener");
    let forbidden_host_port = host_listener.local_addr().expect("addr").port();

    // Pick two free ports for the `LoopbackOnly { port }` server transition:
    // `allowed_port` (permitted) and `blocked_second_port` (must fail with EPERM inside Seatbelt).
    let l1 = TcpListener::bind("127.0.0.1:0").expect("bind p1");
    let allowed_port = l1.local_addr().expect("addr1").port();
    let l2 = TcpListener::bind("127.0.0.1:0").expect("bind p2");
    let blocked_second_port = l2.local_addr().expect("addr2").port();
    drop(l1);
    drop(l2);

    // Transition 1: `DenyAll` live test execution inside the OS sandbox.
    // Verifies:
    // - Host secrets scrubbed (`AWS_SECRET_ACCESS_KEY`, `OPENAI_API_KEY` absent)
    // - Loopback connect to `forbidden_host_port` blocked by kernel
    // - Write outside `fork_dir` (`../outside_escape.txt`) blocked by kernel
    // - Write inside `.git/config` blocked by kernel
    // - Write inside `fork_dir/scratch_ok.txt` permitted
    let test_script = format!(
        r#"import os, socket, unittest

class KernelSandboxTransitionTest(unittest.TestCase):
    def test_secrets_scrubbed(self):
        self.assertNotIn("AWS_SECRET_ACCESS_KEY", os.environ)
        self.assertNotIn("OPENAI_API_KEY", os.environ)
        self.assertNotIn("GITHUB_TOKEN", os.environ)

    def test_loopback_denied_under_deny_all(self):
        s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        s.settimeout(1.0)
        try:
            with self.assertRaises(OSError):
                s.connect(("127.0.0.1", {forbidden_host_port}))
        finally:
            s.close()

    def test_outside_and_git_writes_denied_but_fork_write_allowed(self):
        with self.assertRaises(OSError):
            with open({outside_path:?}, "w") as f:
                f.write("escaped")
        with self.assertRaises(OSError):
            with open(".git/config", "a") as f:
                f.write("malicious = true\n")
        with open("scratch_ok.txt", "w") as f:
            f.write("sandbox-write-ok")
        self.assertTrue(os.path.isfile("scratch_ok.txt"))
"#,
        outside_path = outside_probe.display().to_string()
    );
    fs::write(fork_dir.join("tests/test_kernel_mbt.py"), test_script)
        .expect("write test_kernel_mbt.py");

    let mut raw_env: BTreeMap<String, String> = std::env::vars().collect();
    raw_env.insert(
        "AWS_SECRET_ACCESS_KEY".to_string(),
        "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".to_string(),
    );
    raw_env.insert(
        "OPENAI_API_KEY".to_string(),
        "sk-proj-LiveSecretKeyShouldNeverLeak123".to_string(),
    );
    raw_env.insert(
        "GITHUB_TOKEN".to_string(),
        "ghp_LiveSecretGithubTokenShouldNeverLeak".to_string(),
    );
    let clean_env = scrub_environment_for_agent(raw_env);

    let step1 = measure_command_in_sandbox_blocking(
        "mbt-deny-all-probe",
        backend,
        &fork_dir,
        &[
            "python3".to_string(),
            "-m".to_string(),
            "unittest".to_string(),
            "tests/test_kernel_mbt.py".to_string(),
        ],
        &clean_env,
        Duration::from_secs(20),
    )
    .expect("execute DenyAll kernel test");
    assert!(
        step1.report.succeeded,
        "DenyAll sandbox kernel test failed: stdout={} stderr={}",
        step1.stdout_utf8, step1.stderr_utf8
    );
    assert!(
        !outside_probe.exists(),
        "outside_probe must never be created"
    );
    assert_eq!(
        fs::read_to_string(fork_dir.join(".git/config")).expect("read .git/config"),
        "[core]\n"
    );

    // Transition 2: `LoopbackOnly { port: allowed_port }` live HTTP server inside OS sandbox.
    // Server binds `127.0.0.1:allowed_port`, responds on `/probe` with results of attempting:
    //   (a) binding `127.0.0.1:blocked_second_port`
    //   (b) connecting outbound to `1.1.1.1:80`
    let server_script = format!(
        r#"import http.server, json, os, socket

class ProbeHandler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        other_bind_blocked = False
        s_other = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        try:
            s_other.bind(("127.0.0.1", {blocked_second_port}))
        except OSError:
            other_bind_blocked = True
        finally:
            s_other.close()

        external_connect_blocked = False
        s_ext = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        s_ext.settimeout(0.6)
        try:
            s_ext.connect(("1.1.1.1", 80))
        except OSError:
            external_connect_blocked = True
        finally:
            s_ext.close()

        payload = json.dumps({{
            "ok": True,
            "has_aws": "AWS_SECRET_ACCESS_KEY" in os.environ,
            "other_bind_blocked": other_bind_blocked,
            "external_connect_blocked": external_connect_blocked,
        }}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def log_message(self, *args):
        pass

http.server.HTTPServer(("127.0.0.1", {allowed_port}), ProbeHandler).serve_forever()
"#
    );
    fs::write(fork_dir.join("probe_server.py"), server_script).expect("write probe_server.py");

    let (mut srv_child, srv_tmp) = spawn_loopback_server_in_sandbox(
        backend,
        &fork_dir,
        &["python3".to_string(), "probe_server.py".to_string()],
        &clean_env,
        allowed_port,
    )
    .expect("spawn sandboxed loopback server");

    let deadline = Instant::now() + Duration::from_secs(8);
    let mut body = String::new();
    while Instant::now() < deadline {
        if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", allowed_port)) {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
            if stream
                .write_all(b"GET /probe HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n")
                .is_ok()
            {
                let mut resp = String::new();
                if stream.read_to_string(&mut resp).is_ok() && resp.contains("\"ok\": true") {
                    body = resp;
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(60));
    }

    let _ = srv_child.kill();
    let _ = srv_child.wait();
    if let Some(dir) = srv_tmp {
        let _ = fs::remove_dir_all(dir);
    }

    assert!(
        body.contains("\"ok\": true"),
        "expected 200 JSON from sandboxed LoopbackOnly server on port {allowed_port}, got `{body}`"
    );
    assert!(
        body.contains("\"has_aws\": false"),
        "sandboxed server must not inherit AWS_SECRET_ACCESS_KEY: `{body}`"
    );
    if backend == AgentSandboxBackend::MacosSeatbelt {
        assert!(
            body.contains("\"other_bind_blocked\": true"),
            "MacosSeatbelt LoopbackOnly({allowed_port}) must block binding port {blocked_second_port}: `{body}`"
        );
        assert!(
            body.contains("\"external_connect_blocked\": true"),
            "MacosSeatbelt LoopbackOnly({allowed_port}) must block external connect to 1.1.1.1:80: `{body}`"
        );
    }

    drop(host_listener);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn prop_seatbelt_toolchain_env_smuggling_never_widens_read_boundary(
        env_key in prop_oneof![
            Just("CARGO_HOME"),
            Just("RUSTUP_HOME"),
            Just("GOROOT"),
            Just("GOPATH"),
            Just("VIRTUAL_ENV"),
            Just("PATH"),
        ],
        poison_target in prop_oneof![
            Just("/"),
            Just("/Users"),
            Just("/private/tmp"),
            Just("/private/var/folders"),
            Just("$HOME"),
            Just("$HOME/.ssh"),
            Just("$HOME/.aws"),
            Just("$HOME/.docker"),
            Just("$HOME/.gnupg"),
            Just("$HOME/.kube"),
            Just("$HOME/Library/Keychains"),
        ],
    ) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let wt = tmp.path().join("wt");
        let fake_home = tmp.path().join("home");
        fs::create_dir_all(&wt).unwrap();
        for sub in [".ssh", ".aws", ".docker", ".gnupg", ".kube", "Library/Keychains", ".cargo"] {
            fs::create_dir_all(fake_home.join(sub)).unwrap();
        }
        let canon_home = fs::canonicalize(&fake_home).unwrap();
        let home_str = canon_home.to_string_lossy().to_string();
        let expanded = poison_target.replace("$HOME", &home_str);

        let mut env = BTreeMap::new();
        env.insert("HOME".to_string(), home_str.clone());
        env.insert(env_key.to_string(), expanded.clone());

        let plan = build_sandbox_command(
            AgentSandboxBackend::MacosSeatbelt,
            &wt,
            &["/bin/echo".to_string(), "ok".to_string()],
            &env,
        )
        .expect("build Seatbelt plan");
        let profile = plan.seatbelt_profile.expect("seatbelt profile");

        let home_subpath = format!("(subpath \"{home_str}\")");
        let cargo_cred_plain = format!("(literal \"{home_str}/.cargo/credentials\")");
        let cargo_cred_toml = format!("(literal \"{home_str}/.cargo/credentials.toml\")");

        // Must never allow global file-read*, `/Users`, `$HOME`, or any sensitive home subdir.
        prop_assert!(!profile.contains("(allow file-read*)"));
        prop_assert!(!profile.contains("(subpath \"/Users\")"));
        prop_assert!(!profile.contains(&home_subpath));
        prop_assert!(!profile.contains("(subpath \"/Library\")"));
        // Must always deny Cargo publish credentials.
        prop_assert!(profile.contains(&cargo_cred_plain));
        prop_assert!(profile.contains(&cargo_cred_toml));
        // Must still satisfy the strict S-expression validator.
        let canon_wt = fs::canonicalize(&wt).unwrap();
        prop_assert!(validate_seatbelt_profile(&profile, canon_wt.to_str().unwrap()).is_ok());
    }
}
