//! Model-Based Testing (MBT) State-Machine & Differential HTTP Console Parity Suite for Track 2:
//! Live OS-Sandboxed CoW Fork Test Execution (`execute_workspace_test_replay`), Fork-First Source
//! Discovery (`inspect_workspace_test_source`), Built-In Check Category Isolation, and 1-Click
//! Synthesized Test Export (`POST /api/v1/profiles/export-tests` + CSRF/Auth/SSE invariants).

use std::collections::BTreeMap;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::{header, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use mf_agent::{
    archive_synthesized_profile_tests, default_host_sandbox_backend,
    export_synthesized_profile_tests,
};
use mf_fork::{ForkCreateOptions, ForkManager};
use mf_protocol::{
    ApprovalMode, DashboardSnapshot, ExportProfileTestsRequest, ExportProfileTestsResponse,
    ForkHandle, ForkSpec, MakefastConfig, ProtocolError, StorageBackendPreference,
    TelemetryConsoleSummary, TestReplayRequest, TestReplayResult, TestSourceInspection,
};
use mf_telemetry::ActiveAlarm;
use mf_ui::{
    execute_workspace_test_replay, inspect_workspace_test_source, start_interactive_ui_server,
    AckAlarmRequest, ApprovePrRequest, ConsoleExtendedSnapshot, DestroyForkRequest,
    InteractiveConsoleHandler,
};
use proptest::prelude::*;
use serde_json::{json, Value};

// ===========================================================================
// 1. Stateful CoW Fork & Live Sandbox Test Replay MBT State Machine
// ===========================================================================

#[derive(Debug, Clone)]
enum ForkReplayMbtAction {
    /// Create or update `tests/test_mbt_<slot>.py` in `root_dir` (`should_pass`), which also
    /// writes a side-effect file `dirty_side_effect_<slot>.tmp` in CWD during execution.
    UpsertRootTest { test_slot: u8, should_pass: bool },
    /// Create a real CoW fork `fork-mbt-<fork_slot>` from `root_dir` via `ForkManager`.
    CreateWorkspaceFork { fork_slot: u8 },
    /// Mutate an existing test or add a brand-new fork-only test (`tests/test_fork_only_<slot>.py`)
    /// exclusively inside an active CoW fork without modifying `root_dir`.
    MutateTestInForkOnly {
        fork_slot: u8,
        test_slot: u8,
        fork_only: bool,
        should_pass: bool,
    },
    /// Toggle safe vs. lock-hazard SQL migration (`migrations/001_mbt.sql`) in `root_dir` or an active fork.
    SetSqlMigrationHazard {
        target_fork_opt: Option<u8>,
        has_hazard: bool,
    },
    /// Destroy `fork-mbt-<fork_slot>` via `ForkManager`.
    DestroyFork { fork_slot: u8 },
    /// Execute `execute_workspace_test_replay` against a runnable Python test with `fork_selector`
    /// (`0 => None`, `1..=3 => Some("fork-mbt-<k>")`).
    ReplayRunnableTest {
        fork_selector: u8,
        test_slot: u8,
        fork_only: bool,
    },
    /// Execute `execute_workspace_test_replay` against a built-in Makefast proof category check slug.
    ReplayBuiltinCategoryCheck { slug_idx: usize },
}

const BUILTIN_CATEGORY_SLUGS: &[&str] = &[
    "trifork_replay",
    "sql_lock_lint",
    "cow_fork_isolation",
    "iac_blast_radius",
];

#[derive(Debug, Clone)]
struct ForkModelState {
    handle: ForkHandle,
    tests: BTreeMap<String, bool>,
    sql_has_hazard: Option<bool>,
}

struct LiveForkReplayOracle {
    root_tests: BTreeMap<String, bool>,
    root_test_bytes: BTreeMap<String, Vec<u8>>,
    root_sql_has_hazard: Option<bool>,
    /// Preserves insertion/active order via deterministic `BTreeMap` keyed by `fork_id`.
    active_forks: BTreeMap<String, ForkModelState>,
}

impl LiveForkReplayOracle {
    fn new() -> Self {
        Self {
            root_tests: BTreeMap::new(),
            root_test_bytes: BTreeMap::new(),
            root_sql_has_hazard: None,
            active_forks: BTreeMap::new(),
        }
    }

    fn fork_id(slot: u8) -> String {
        format!("fork-mbt-{}", slot % 3)
    }

    fn test_rel_path(slot: u8, fork_only: bool) -> String {
        let s = slot % 3;
        if fork_only {
            format!("tests/test_fork_only_{s}.py")
        } else {
            format!("tests/test_mbt_{s}.py")
        }
    }

    fn render_python_unittest(slot: u8, fork_only: bool, should_pass: bool) -> Vec<u8> {
        let s = slot % 3;
        let expected = if should_pass { 1 } else { 2 };
        let label = if fork_only { "ForkOnly" } else { "RootMbt" };
        format!(
            r#"import unittest

class {label}Suite{s}(unittest.TestCase):
    def test_case_{s}(self):
        with open("dirty_side_effect_{s}.tmp", "w") as f:
            f.write("mutated-inside-sandbox")
        self.assertEqual(1, {expected})
"#
        )
        .into_bytes()
    }

    fn write_sql_migration(base_dir: &Path, has_hazard: bool) {
        let mig_dir = base_dir.join("migrations");
        fs::create_dir_all(&mig_dir).expect("create migrations/");
        let sql = if has_hazard {
            // Non-CONCURRENTLY `CREATE INDEX` without `SET lock_timeout` triggers `MF-SQL-001` & `MF-SQL-005`.
            "CREATE INDEX idx_mbt_orders ON mbt_orders (id);\n"
        } else {
            "SET lock_timeout = '2s';\nCREATE TABLE IF NOT EXISTS mbt_orders (id BIGINT PRIMARY KEY);\n"
        };
        fs::write(mig_dir.join("001_mbt.sql"), sql).expect("write 001_mbt.sql");
    }

    fn active_fork_handles(&self) -> Vec<ForkHandle> {
        self.active_forks
            .values()
            .map(|f| f.handle.clone())
            .collect()
    }

    fn assert_root_cleanliness(&self, root_dir: &Path) {
        // 1. No sandbox test side-effect `.tmp` file may ever appear in `root_dir`.
        for entry in fs::read_dir(root_dir).expect("read root_dir") {
            let entry = entry.expect("dir entry");
            let name = entry.file_name().to_string_lossy().to_string();
            assert!(
                !name.starts_with("dirty_side_effect_"),
                "test execution side effect `{name}` leaked into workspace root `{}`!",
                root_dir.display()
            );
        }

        // 2. Root test files match exact expected root contents (zero bleed from fork-only edits).
        for (rel, expected_bytes) in &self.root_test_bytes {
            let actual = fs::read(root_dir.join(rel)).expect("read root test");
            assert_eq!(
                &actual, expected_bytes,
                "root test `{rel}` mutated unexpectedly"
            );
        }
        for s in 0..3 {
            let fork_only_rel = Self::test_rel_path(s, true);
            assert!(
                !root_dir.join(&fork_only_rel).exists(),
                "fork-only test `{fork_only_rel}` leaked into workspace root"
            );
        }
    }
}

fn arb_fork_replay_action() -> impl Strategy<Value = ForkReplayMbtAction> {
    prop_oneof![
        3 => (0u8..3, any::<bool>()).prop_map(|(test_slot, should_pass)| {
            ForkReplayMbtAction::UpsertRootTest {
                test_slot,
                should_pass,
            }
        }),
        3 => (0u8..3).prop_map(|fork_slot| ForkReplayMbtAction::CreateWorkspaceFork { fork_slot }),
        3 => (0u8..3, 0u8..3, any::<bool>(), any::<bool>()).prop_map(
            |(fork_slot, test_slot, fork_only, should_pass)| {
                ForkReplayMbtAction::MutateTestInForkOnly {
                    fork_slot,
                    test_slot,
                    fork_only,
                    should_pass,
                }
            }
        ),
        2 => (proptest::option::of(0u8..3), any::<bool>()).prop_map(
            |(target_fork_opt, has_hazard)| ForkReplayMbtAction::SetSqlMigrationHazard {
                target_fork_opt,
                has_hazard,
            }
        ),
        2 => (0u8..3).prop_map(|fork_slot| ForkReplayMbtAction::DestroyFork { fork_slot }),
        5 => (0u8..4, 0u8..3, any::<bool>()).prop_map(
            |(fork_selector, test_slot, fork_only)| ForkReplayMbtAction::ReplayRunnableTest {
                fork_selector,
                test_slot,
                fork_only,
            }
        ),
        2 => (0usize..BUILTIN_CATEGORY_SLUGS.len())
            .prop_map(|slug_idx| ForkReplayMbtAction::ReplayBuiltinCategoryCheck { slug_idx }),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 20,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// Stateful MBT state machine executing randomized sequences of CoW fork creation/destruction,
    /// root vs. fork-only test mutations, SQL lock-hazard toggles, and live OS-sandboxed test replays.
    #[test]
    fn mbt_live_cow_fork_test_replay_isolation_and_lifecycle_state_machine(
        actions in proptest::collection::vec(arb_fork_replay_action(), 6..=14)
    ) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root_dir = tmp.path().join("repo");
        let state_dir = root_dir.join(".makefast");
        let forks_target_root = tmp.path().join("forks-pool");
        let fork_meta_dir = tmp.path().join("fork-meta");
        fs::create_dir_all(root_dir.join("tests")).expect("create tests/");
        fs::create_dir_all(&state_dir).expect("create .makefast");
        fs::write(
            root_dir.join("makefast.toml"),
            "[project]\nname = \"mbt-replay\"\n\n[approval]\nmode = \"ask\"\n",
        )
        .expect("write makefast.toml");

        let mut config = MakefastConfig::named("mbt-replay");
        config.approval.mode = ApprovalMode::Ask;

        let fork_mgr = ForkManager::new(&fork_meta_dir).expect("ForkManager::new");
        let mut oracle = LiveForkReplayOracle::new();
        let mut fork_epoch = 0u64;

        // Seed `test_mbt_0.py` (passing) so early replay transitions always have at least one runnable test.
        {
            let rel0 = LiveForkReplayOracle::test_rel_path(0, false);
            let bytes0 = LiveForkReplayOracle::render_python_unittest(0, false, true);
            fs::write(root_dir.join(&rel0), &bytes0).expect("seed test_mbt_0.py");
            oracle.root_tests.insert(rel0.clone(), true);
            oracle.root_test_bytes.insert(rel0, bytes0);
        }

        for action in actions {
            match action {
                ForkReplayMbtAction::UpsertRootTest {
                    test_slot,
                    should_pass,
                } => {
                    let rel = LiveForkReplayOracle::test_rel_path(test_slot, false);
                    let bytes =
                        LiveForkReplayOracle::render_python_unittest(test_slot, false, should_pass);
                    fs::write(root_dir.join(&rel), &bytes).expect("write root test");
                    oracle.root_tests.insert(rel.clone(), should_pass);
                    oracle.root_test_bytes.insert(rel, bytes);
                }

                ForkReplayMbtAction::CreateWorkspaceFork { fork_slot } => {
                    let fid = LiveForkReplayOracle::fork_id(fork_slot);
                    // Destroy any previous fork occupying this slot first so `ForkManager` id stays fresh.
                    if oracle.active_forks.remove(&fid).is_some() {
                        let _ = fork_mgr.destroy_fork(&fid);
                    }
                    fork_epoch += 1;
                    let target_sub = forks_target_root.join(format!("e{fork_epoch}"));
                    let mut handle = fork_mgr
                        .create_fork_with_options(
                            &ForkSpec {
                                fork_id: fid.clone(),
                                source_dir: root_dir.display().to_string(),
                                target_root: target_sub.display().to_string(),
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
                        .expect("create CoW fork");
                    // Mark `network_sealed = true` in Console handle metadata so `egress_network_seal` passes.
                    handle.network_sealed = true;

                    oracle.active_forks.insert(
                        fid,
                        ForkModelState {
                            handle,
                            tests: oracle.root_tests.clone(),
                            sql_has_hazard: oracle.root_sql_has_hazard,
                        },
                    );
                }

                ForkReplayMbtAction::MutateTestInForkOnly {
                    fork_slot,
                    test_slot,
                    fork_only,
                    should_pass,
                } => {
                    let fid = LiveForkReplayOracle::fork_id(fork_slot);
                    if let Some(fstate) = oracle.active_forks.get_mut(&fid) {
                        let rel = LiveForkReplayOracle::test_rel_path(test_slot, fork_only);
                        let bytes = LiveForkReplayOracle::render_python_unittest(
                            test_slot,
                            fork_only,
                            should_pass,
                        );
                        let fdir = PathBuf::from(&fstate.handle.fork_dir);
                        fs::create_dir_all(fdir.join("tests")).expect("fork tests/");
                        // Break any hardlink via temp-file rename so `HardlinkCopy` fallback never mutates root!
                        let tmp_file = fdir.join(format!("tests/.tmp_edit_{fork_slot}_{test_slot}"));
                        fs::write(&tmp_file, &bytes).expect("write fork tmp test");
                        fs::rename(&tmp_file, fdir.join(&rel)).expect("atomic rename in fork");
                        fstate.tests.insert(rel, should_pass);
                    }
                }

                ForkReplayMbtAction::SetSqlMigrationHazard {
                    target_fork_opt,
                    has_hazard,
                } => match target_fork_opt {
                    None => {
                        LiveForkReplayOracle::write_sql_migration(&root_dir, has_hazard);
                        oracle.root_sql_has_hazard = Some(has_hazard);
                    }
                    Some(fslot) => {
                        let fid = LiveForkReplayOracle::fork_id(fslot);
                        if let Some(fstate) = oracle.active_forks.get_mut(&fid) {
                            let fdir = PathBuf::from(&fstate.handle.fork_dir);
                            // Break hardlink if `001_mbt.sql` was cloned from root.
                            let _ = fs::remove_file(fdir.join("migrations/001_mbt.sql"));
                            LiveForkReplayOracle::write_sql_migration(&fdir, has_hazard);
                            fstate.sql_has_hazard = Some(has_hazard);
                        }
                    }
                },

                ForkReplayMbtAction::DestroyFork { fork_slot } => {
                    let fid = LiveForkReplayOracle::fork_id(fork_slot);
                    if oracle.active_forks.remove(&fid).is_some() {
                        let _ = fork_mgr.destroy_fork(&fid);
                    }
                }

                ForkReplayMbtAction::ReplayRunnableTest {
                    fork_selector,
                    test_slot,
                    fork_only,
                } => {
                    let rel = LiveForkReplayOracle::test_rel_path(test_slot, fork_only);
                    let req_fork_id = if fork_selector == 0 {
                        None
                    } else {
                        Some(LiveForkReplayOracle::fork_id(fork_selector - 1))
                    };
                    let forks_vec = oracle.active_fork_handles();

                    let res = execute_workspace_test_replay(
                        Some(&root_dir),
                        Some(&state_dir),
                        &config,
                        &forks_vec,
                        &[],
                        None,
                        &TestReplayRequest {
                            test_id: rel.clone(),
                            test_name: rel.clone(),
                            fork_id: req_fork_id.clone(),
                            session_id: None,
                        },
                    );

                    // Determine oracle prediction!
                    let requested_missing = req_fork_id
                        .as_ref()
                        .is_some_and(|id| !oracle.active_forks.contains_key(id));

                    if requested_missing {
                        prop_assert!(!res.passed);
                        prop_assert!(res.fork_id.is_none());
                        prop_assert!(res.executed_command.is_none());
                        prop_assert!(res
                            .assertions
                            .iter()
                            .any(|a| a.check == "cow_fork_lookup" && !a.passed));
                    } else {
                        let selected_fstate = match &req_fork_id {
                            Some(id) => oracle.active_forks.get(id),
                            None => oracle.active_forks.values().next(),
                        };

                        let expected_test_outcome: Option<bool> =
                            if let Some(fstate) = selected_fstate {
                                fstate.tests.get(&rel).copied()
                            } else {
                                oracle.root_tests.get(&rel).copied()
                            };

                        if let Some(should_pass_test) = expected_test_outcome {
                            prop_assert!(
                                res.executed_command.is_some(),
                                "expected runnable command for `{rel}`, got None (assertions={:?})",
                                res.assertions
                            );
                            prop_assert_eq!(
                                res.sandbox_backend,
                                Some(default_host_sandbox_backend())
                            );
                            let expected_exit = if should_pass_test { 0 } else { 1 };
                            prop_assert_eq!(res.exit_code, Some(expected_exit));
                            prop_assert_eq!(res.assertions[0].check.as_str(), "live_fork_test_execution");
                            prop_assert_eq!(res.assertions[0].passed, should_pass_test);
                        } else {
                            prop_assert!(res.executed_command.is_none());
                            prop_assert!(res.exit_code.is_none());
                        }

                        let effective_sql_hazard = selected_fstate
                            .and_then(|f| f.sql_has_hazard)
                            .or(oracle.root_sql_has_hazard);

                        if let Some(has_hazard) = effective_sql_hazard {
                            let sql_assert = res
                                .assertions
                                .iter()
                                .find(|a| a.check == "sql_migration_lock_lint")
                                .expect("expected sql_migration_lock_lint assertion");
                            prop_assert_eq!(sql_assert.passed, !has_hazard);
                        }

                        let all_ok = res.assertions.iter().all(|a| a.passed);
                        prop_assert_eq!(res.passed, all_ok);
                    }
                }

                ForkReplayMbtAction::ReplayBuiltinCategoryCheck { slug_idx } => {
                    let slug = BUILTIN_CATEGORY_SLUGS[slug_idx];
                    let forks_vec = oracle.active_fork_handles();
                    let res = execute_workspace_test_replay(
                        Some(&root_dir),
                        Some(&state_dir),
                        &config,
                        &forks_vec,
                        &[],
                        None,
                        &TestReplayRequest {
                            test_id: slug.to_string(),
                            test_name: slug.to_string(),
                            fork_id: None,
                            session_id: None,
                        },
                    );
                    // Built-in category checks must NEVER invoke binary `live_fork_test_execution`.
                    prop_assert!(res.executed_command.is_none());
                    prop_assert!(res.exit_code.is_none());
                    prop_assert!(res.sandbox_backend.is_none());
                    prop_assert!(!res
                        .assertions
                        .iter()
                        .any(|a| a.check == "live_fork_test_execution"));
                }
            }

            oracle.assert_root_cleanliness(&root_dir);
        }
    }
}

// ===========================================================================
// 2. Live HTTP Console Server MBT: Auth, CSRF, SSE, Export, Source, & Replay
// ===========================================================================

struct LiveWorkspaceTestConsoleHandler {
    root_dir: PathBuf,
    state_dir: PathBuf,
    config: MakefastConfig,
    forks: Mutex<Vec<ForkHandle>>,
}

impl InteractiveConsoleHandler for LiveWorkspaceTestConsoleHandler {
    fn extended_snapshot(&self) -> Result<ConsoleExtendedSnapshot, ProtocolError> {
        let forks = self.forks.lock().expect("lock forks").clone();
        Ok(ConsoleExtendedSnapshot {
            snapshot: DashboardSnapshot {
                project_name: self.config.project.name.clone(),
                approval_mode: self.config.approval.mode,
                cloud: None,
                public_key_hex: String::new(),
                active_forks: forks,
                recent_runs: Vec::new(),
                recent_incidents: Vec::new(),
                recent_receipts: Vec::new(),
                queued_jobs: Vec::new(),
            },
            active_alarms: Vec::new(),
            dashboards: Vec::new(),
            changelog: Vec::new(),
            push_subscriptions_count: 0,
            feature_profiles: Vec::new(),
            telemetry_summary: TelemetryConsoleSummary::default(),
            aws_emulator: None,
            aws_live: None,
            feature_aggregate: None,
            fork_topology: None,
            replay_sessions: Vec::new(),
            pr_approvals: Vec::new(),
        })
    }

    fn ack_alarm(&self, req: AckAlarmRequest) -> Result<ActiveAlarm, ProtocolError> {
        Err(ProtocolError::Operation(format!(
            "no alarm `{}`",
            req.alarm_id
        )))
    }

    fn approve_pr(&self, req: ApprovePrRequest) -> Result<Value, ProtocolError> {
        Ok(json!({ "repo": req.repo, "pr_number": req.pr_number, "approved": req.approved }))
    }

    fn destroy_fork(&self, req: DestroyForkRequest) -> Result<bool, ProtocolError> {
        let mut g = self.forks.lock().expect("lock forks");
        let before = g.len();
        g.retain(|f| f.fork_id != req.fork_id);
        Ok(g.len() < before)
    }

    fn inspect_test_source(
        &self,
        test_id: &str,
        test_name: &str,
    ) -> Result<TestSourceInspection, ProtocolError> {
        Ok(inspect_workspace_test_source(
            Some(&self.root_dir),
            &self.config,
            test_id,
            test_name,
        ))
    }

    fn replay_test(&self, req: TestReplayRequest) -> Result<TestReplayResult, ProtocolError> {
        let forks = self.forks.lock().expect("lock forks").clone();
        Ok(execute_workspace_test_replay(
            Some(&self.root_dir),
            Some(&self.state_dir),
            &self.config,
            &forks,
            &[],
            None,
            &req,
        ))
    }

    fn export_profile_tests(
        &self,
        req: ExportProfileTestsRequest,
    ) -> Result<ExportProfileTestsResponse, ProtocolError> {
        export_synthesized_profile_tests(&self.root_dir, &self.state_dir, &req)
            .map_err(ProtocolError::from)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mbt_live_http_console_replay_source_export_auth_csrf_and_sse_transitions() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root_dir = tmp.path().join("http-repo");
    let state_dir = root_dir.join(".makefast");
    fs::create_dir_all(root_dir.join("tests")).expect("create tests/");
    fs::create_dir_all(state_dir.join("replays")).expect("create replays/");
    fs::write(
        root_dir.join("makefast.toml"),
        "[project]\nname = \"http-mbt-svc\"\n\n[approval]\nmode = \"ask\"\n",
    )
    .expect("write makefast.toml");

    let config = MakefastConfig::named("http-mbt-svc");

    // Seed archived synthesized test + replay corpus for `prof-http-01`.
    let synth_test_code = br#"import unittest

class PromotedHttpSuite(unittest.TestCase):
    def test_promoted_math(self):
        self.assertEqual(21 * 2, 42)
"#;
    archive_synthesized_profile_tests(
        &state_dir,
        "prof-http-01",
        &[(
            "tests/test_http_promoted.py".to_string(),
            synth_test_code.to_vec(),
        )],
    )
    .expect("archive synthesized test");
    fs::write(
        state_dir.join("replays/auto-prof-http-01.json"),
        br#"{"service_name":"http-mbt-svc","exchanges":[]}"#,
    )
    .expect("seed replay corpus");

    let handler = Arc::new(LiveWorkspaceTestConsoleHandler {
        root_dir: root_dir.clone(),
        state_dir: state_dir.clone(),
        config: config.clone(),
        forks: Mutex::new(Vec::new()),
    });

    let token = "mbt-console-bearer-secret".to_string();
    let server = start_interactive_ui_server(
        "127.0.0.1:0".parse::<SocketAddr>().expect("addr"),
        handler,
        Some(token.clone()),
    )
    .await
    .expect("start_interactive_ui_server");
    let base_url = format!("http://{}", server.local_addr());
    let client = Client::builder(TokioExecutor::new()).build_http::<Full<Bytes>>();

    // Step 1: Unauthenticated requests across all new endpoints MUST fail closed with 401.
    for (method, path, body) in [
        (
            Method::GET,
            "/api/v1/tests/source?test_id=test_promoted_math",
            "",
        ),
        (
            Method::POST,
            "/api/v1/tests/replay",
            r#"{"test_id":"tests/test_http_promoted.py","test_name":"tests/test_http_promoted.py"}"#,
        ),
        (
            Method::POST,
            "/api/v1/profiles/export-tests",
            r#"{"profile_id":"prof-http-01"}"#,
        ),
        (Method::POST, "/api/v1/ci/init", r#"{"write":false}"#),
        (
            Method::POST,
            "/api/v1/ci/optimize",
            r#"{"verify_in_forks":false}"#,
        ),
    ] {
        let mut builder = Request::builder()
            .method(method.clone())
            .uri(format!("{base_url}{path}"));
        if method == Method::POST {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
        }
        let resp = client
            .request(builder.body(Full::new(Bytes::from(body))).expect("req"))
            .await
            .expect("http send");
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "unauthenticated {method} {path} must return 401"
        );
    }

    // Step 2: Cross-port Origin CSRF attempts WITH valid Bearer token MUST fail closed with 403.
    for (path, body) in [
        (
            "/api/v1/tests/replay",
            r#"{"test_id":"tests/test_http_promoted.py","test_name":"tests/test_http_promoted.py"}"#,
        ),
        (
            "/api/v1/profiles/export-tests",
            r#"{"profile_id":"prof-http-01"}"#,
        ),
        ("/api/v1/ci/init", r#"{"write":false}"#),
        ("/api/v1/ci/optimize", r#"{"verify_in_forks":false}"#),
    ] {
        let req = Request::builder()
            .method(Method::POST)
            .uri(format!("{base_url}{path}"))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::ORIGIN, "http://127.0.0.1:1")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from(body)))
            .expect("csrf req");
        let resp = client.request(req).await.expect("csrf send");
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "cross-port Origin POST {path} must return 403"
        );
    }

    // Step 3: Traversal export (`../escape`) returns 400 Bad Request and writes nothing.
    let bad_export_req = Request::builder()
        .method(Method::POST)
        .uri(format!("{base_url}/api/v1/profiles/export-tests"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(
            r#"{"profile_id":"prof-http-01","target_dir":"../escape"}"#,
        )))
        .expect("bad export req");
    let bad_export_resp = client.request(bad_export_req).await.expect("send");
    assert_eq!(bad_export_resp.status(), StatusCode::BAD_REQUEST);
    assert!(!tmp.path().join("escape").exists());

    // Step 4: Valid 1-click export (`tests/promoted`) returns 200 OK and materializes files.
    let ok_export_req = Request::builder()
        .method(Method::POST)
        .uri(format!("{base_url}/api/v1/profiles/export-tests"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(
            r#"{"profile_id":"prof-http-01","target_dir":"tests/promoted"}"#,
        )))
        .expect("ok export req");
    let ok_export_resp = client.request(ok_export_req).await.expect("send");
    assert_eq!(ok_export_resp.status(), StatusCode::OK);
    let export_bytes = ok_export_resp
        .into_body()
        .collect()
        .await
        .expect("collect")
        .to_bytes();
    let export_parsed: ExportProfileTestsResponse =
        serde_json::from_slice(&export_bytes).expect("parse ExportProfileTestsResponse");
    assert_eq!(export_parsed.target_dir, "tests/promoted");
    assert_eq!(
        export_parsed.exported_files,
        vec!["tests/promoted/test_http_promoted.py".to_string()]
    );
    assert_eq!(
        export_parsed.exported_corpus_path.as_deref(),
        Some("tests/promoted/auto-prof-http-01.json")
    );

    // Step 5: Inspect newly exported test source via `GET /api/v1/tests/source`.
    let src_req = Request::builder()
        .method(Method::GET)
        .uri(format!(
            "{base_url}/api/v1/tests/source?test_id=test_promoted_math&test_name=tests/promoted/test_http_promoted.py"
        ))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Full::new(Bytes::new()))
        .expect("source req");
    let src_resp = client.request(src_req).await.expect("send");
    assert_eq!(src_resp.status(), StatusCode::OK);
    let src_bytes = src_resp
        .into_body()
        .collect()
        .await
        .expect("collect")
        .to_bytes();
    let src_parsed: TestSourceInspection =
        serde_json::from_slice(&src_bytes).expect("parse TestSourceInspection");
    assert_eq!(src_parsed.language, "python");
    assert_eq!(src_parsed.file_path, "tests/promoted/test_http_promoted.py");
    assert!(src_parsed.source_code.contains("def test_promoted_math"));

    // Step 6: Replay the newly exported test via `POST /api/v1/tests/replay` and verify
    // differential parity against direct `execute_workspace_test_replay`.
    let replay_payload = TestReplayRequest {
        test_id: "test_promoted_math".to_string(),
        test_name: "tests/promoted/test_http_promoted.py".to_string(),
        fork_id: None,
        session_id: None,
    };
    let replay_http_req = Request::builder()
        .method(Method::POST)
        .uri(format!("{base_url}/api/v1/tests/replay"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(
            serde_json::to_vec(&replay_payload).expect("json"),
        )))
        .expect("replay req");
    let replay_http_resp = client.request(replay_http_req).await.expect("send");
    assert_eq!(replay_http_resp.status(), StatusCode::OK);
    let replay_bytes = replay_http_resp
        .into_body()
        .collect()
        .await
        .expect("collect")
        .to_bytes();
    let http_res: TestReplayResult =
        serde_json::from_slice(&replay_bytes).expect("parse TestReplayResult");

    let direct_res = execute_workspace_test_replay(
        Some(&root_dir),
        Some(&state_dir),
        &config,
        &[],
        &[],
        None,
        &replay_payload,
    );

    assert!(http_res.passed);
    assert_eq!(http_res.passed, direct_res.passed);
    assert_eq!(http_res.exit_code, Some(0));
    assert_eq!(http_res.exit_code, direct_res.exit_code);
    assert_eq!(http_res.executed_command, direct_res.executed_command);
    assert_eq!(http_res.sandbox_backend, direct_res.sandbox_backend);
    assert_eq!(http_res.assertions[0].check, "live_fork_test_execution");
    assert!(http_res.assertions[0].passed);

    server.shutdown().await;
}
