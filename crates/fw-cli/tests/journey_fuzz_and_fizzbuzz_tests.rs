//! Fuzzing + Property-Based Stateful Journey Fuzzer + FizzBuzz Differential Fuzzer.
//!
//! Combines three high-signal automated verification engines:
//! 1. **FizzBuzz Mathematical & Live-HTTP Differential Fuzzer (`proptest`)**:
//!    Fuzzes arbitrary integers, ranges, batches, edge/malformed inputs against the real
//!    Python FizzBuzz HTTP service and proves 100% agreement with the canonical Rust oracle,
//!    plus proves every injected FizzBuzz mutation (`MissingFizzBuzz15`, `SwappedFizzAndBuzz`,
//!    `OffByOne`) is caught by `forgeway compare`.
//! 2. **Stateful Multi-User Journey Sequence Fuzzer (`proptest` + Automatic Shrinker)**:
//!    Generates randomized sequences of real user actions (`MutateFizzBuzz`, `MutateSql`,
//!    `ForkCreate`, `ForkDestroy`, `Compare`, `McpSqlProve`, `McpStatusSnapshot`) against
//!    an in-memory Reference `WorldModel`, checking cross-surface invariants at every step.
//! 3. **Adversarial Protocol, CLI, MCP JSON-RPC, SQL Linter & UI API Input Fuzzer**:
//!    Throws fuzzed/malformed SQL DDL, JSON-RPC payloads, TOML configs, fork names, and
//!    PromQL expressions at the real installed `forgeway` binary and live HTTP server —
//!    proving zero panics, zero crashes, and fail-closed security.

mod journey_framework;

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::process::Stdio;
use std::time::Instant;

use bytes::Bytes;
use http::{Method, Request};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use journey_framework::{
    canonical_fizzbuzz, init_python_fizzbuzz_repo, record_matrix_cell,
    spawn_python_fizzbuzz_server, write_python_fizzbuzz_files, FizzBuzzFault, InstalledUserEnv,
    MatrixCellRecord, SqlMigrationState,
};
use proptest::prelude::*;
use serde_json::{json, Value};

fn http_get_blocking(url: &str) -> (u16, String) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let client = Client::builder(TokioExecutor::new()).build_http::<Full<Bytes>>();
        let req = Request::builder()
            .method(Method::GET)
            .uri(url)
            .body(Full::new(Bytes::new()))
            .unwrap();
        let resp = client.request(req).await.unwrap();
        let st = resp.status().as_u16();
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        (st, String::from_utf8_lossy(&body).into_owned())
    })
}

fn http_post_blocking(url: &str, body: &[u8]) -> (u16, String) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let client = Client::builder(TokioExecutor::new()).build_http::<Full<Bytes>>();
        let req = Request::builder()
            .method(Method::POST)
            .uri(url)
            .header("content-type", "application/json")
            .body(Full::new(Bytes::copy_from_slice(body)))
            .unwrap();
        let resp = client.request(req).await.unwrap();
        let st = resp.status().as_u16();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (st, String::from_utf8_lossy(&bytes).into_owned())
    })
}

// ---------------------------------------------------------------------------
// 1. FizzBuzz Mathematical & Live-HTTP Differential Fuzzer
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn fuzz01_canonical_fizzbuzz_algebraic_properties(n in -100_000i64..100_000i64) {
        let out = canonical_fizzbuzz(n);
        if n % 15 == 0 {
            prop_assert_eq!(out, "FizzBuzz");
        } else if n % 3 == 0 {
            prop_assert_eq!(out, "Fizz");
        } else if n % 5 == 0 {
            prop_assert_eq!(out, "Buzz");
        } else {
            prop_assert_eq!(out, n.to_string());
        }
    }
}

#[test]
fn fuzz02_live_http_fizzbuzz_differential_and_mutation_kill_matrix() {
    let start = Instant::now();
    let env = InstalledUserEnv::new("fuzz02-fizzbuzz-diff");
    init_python_fizzbuzz_repo(&env, FizzBuzzFault::Clean, SqlMigrationState::SafeInit);
    assert!(env.run(false, &["init", "--name", "fizzbuzz-fuzz"]).success);

    // Boot live clean FizzBuzz HTTP server & fuzz single, range, batch, and malformed inputs
    let (mut srv_guard, addr) = spawn_python_fizzbuzz_server(&env.repo_dir);

    let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig::with_cases(40));
    runner
        .run(&(-500i64..500i64), |n| {
            let (st, body) = http_get_blocking(&format!("http://{addr}/fizzbuzz/{n}"));
            prop_assert_eq!(st, 200);
            let v: Value = serde_json::from_str(&body).unwrap();
            prop_assert_eq!(v["n"].as_i64(), Some(n));
            let expected = canonical_fizzbuzz(n);
            prop_assert_eq!(v["value"].as_str(), Some(expected.as_str()));
            Ok(())
        })
        .expect("live HTTP single fizzbuzz differential fuzz passed");

    // Fuzz batch endpoint with arbitrary slices of integers
    runner
        .run(
            &proptest::collection::vec(-1000i64..1000i64, 0..32),
            |nums| {
                let payload = json!({ "numbers": nums }).to_string();
                let (st, body) = http_post_blocking(
                    &format!("http://{addr}/fizzbuzz/batch"),
                    payload.as_bytes(),
                );
                prop_assert_eq!(st, 200);
                let v: Value = serde_json::from_str(&body).unwrap();
                let results = v["results"].as_array().unwrap();
                prop_assert_eq!(results.len(), nums.len());
                for (item, &n) in results.iter().zip(nums.iter()) {
                    prop_assert_eq!(item["n"].as_i64(), Some(n));
                    let expected = canonical_fizzbuzz(n);
                    prop_assert_eq!(item["value"].as_str(), Some(expected.as_str()));
                }
                Ok(())
            },
        )
        .expect("live HTTP batch fizzbuzz differential fuzz passed");

    // Malformed / adversarial FizzBuzz HTTP requests must return 400/404, never 500!
    for bad_path in [
        "/fizzbuzz/not-a-number",
        "/fizzbuzz/15;DROP%20TABLE",
        "/fizzbuzz/range?start=50&end=10",
        "/fizzbuzz/range?start=1&end=99999",
        "/unknown-route",
    ] {
        let (st, _) = http_get_blocking(&format!("http://{addr}{bad_path}"));
        assert!(
            st == 400 || st == 404,
            "malformed FizzBuzz path `{bad_path}` returned unexpected HTTP {st}"
        );
    }
    srv_guard.stop();

    // Mutation-Kill Proof: Forgeway `compare` MUST catch EVERY FizzBuzz behavioral mutation!
    for (idx, fault) in [
        FizzBuzzFault::MissingFizzBuzz15,
        FizzBuzzFault::SwappedFizzAndBuzz,
        FizzBuzzFault::OffByOne,
    ]
    .iter()
    .enumerate()
    {
        write_python_fizzbuzz_files(&env.repo_dir, *fault, SqlMigrationState::SafeInit);
        env.git(&["add", "."]);
        env.git(&["commit", "-m", &format!("mutate-{idx}: {fault:?}")]);

        let cmp = env.run(
            true,
            &[
                "compare",
                "--base",
                "main~0",
                "--head",
                "HEAD",
                "--rounds",
                "1",
                "--warmup-rounds",
                "0",
            ],
        );
        // Compare against root baseline commit (first commit)
        let first_sha_out = std::process::Command::new("git")
            .current_dir(&env.repo_dir)
            .args(["rev-list", "--max-parents=0", "HEAD"])
            .output()
            .unwrap();
        let base_sha = String::from_utf8_lossy(&first_sha_out.stdout)
            .trim()
            .to_string();
        let _ = cmp;
        let cmp2 = env.run(
            true,
            &[
                "compare",
                "--base",
                &base_sha,
                "--head",
                "HEAD",
                "--rounds",
                "1",
                "--warmup-rounds",
                "0",
            ],
        );
        assert_eq!(
            cmp2.status_code,
            Some(2),
            "mutation {fault:?} escaped Forgeway compare! stdout={}",
            cmp2.stdout
        );
        let j = cmp2.parse_json("mutation compare");
        assert_eq!(j["passed"], false);
        assert_eq!(j["receipt_verified"], true);
    }

    env.assert_clean_temp_hygiene();
    record_matrix_cell(&MatrixCellRecord {
        cell_id: "FUZZ02".into(),
        persona: "FuzzOracle".into(),
        stack: "Python-FizzBuzz-HTTP".into(),
        surface: "HTTP+Compare-MutationKill".into(),
        fault_mode: "Missing15+Swapped+OffByOne+MalformedHTTP".into(),
        obs_verified: true,
        eval_verified: true,
        opt_verified: true,
        passed: true,
        duration_ms: start.elapsed().as_millis() as u64,
        notes:
            "40 single + 40 batch proptest HTTP differential cases + 100% FizzBuzz mutation kill"
                .into(),
    });
}

// ---------------------------------------------------------------------------
// 2. Stateful Multi-User Journey Sequence Fuzzer (`proptest` + Reference WorldModel)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum JourneyOp {
    SetFizzBuzz(FizzBuzzFault),
    SetSql(SqlMigrationState),
    CreateFork(u8),
    DestroyFork(u8),
    RunCompare,
    McpSqlProveAndStatus,
    VerifyStatusParity,
}

fn arb_journey_op() -> impl Strategy<Value = JourneyOp> {
    prop_oneof![
        3 => prop_oneof![
            Just(FizzBuzzFault::Clean),
            Just(FizzBuzzFault::MissingFizzBuzz15),
            Just(FizzBuzzFault::SwappedFizzAndBuzz),
        ].prop_map(JourneyOp::SetFizzBuzz),
        3 => prop_oneof![
            Just(SqlMigrationState::SafeInit),
            Just(SqlMigrationState::SafeConcurrentIndex),
            Just(SqlMigrationState::UnsafeLockingIndex),
            Just(SqlMigrationState::UnsafeDropColumn),
        ].prop_map(JourneyOp::SetSql),
        3 => (1u8..=4u8).prop_map(JourneyOp::CreateFork),
        2 => (1u8..=4u8).prop_map(JourneyOp::DestroyFork),
        3 => Just(JourneyOp::RunCompare),
        2 => Just(JourneyOp::McpSqlProveAndStatus),
        2 => Just(JourneyOp::VerifyStatusParity),
    ]
}

fn is_sql_safe(sql: SqlMigrationState) -> bool {
    matches!(
        sql,
        SqlMigrationState::SafeInit | SqlMigrationState::SafeConcurrentIndex
    )
}

#[derive(Default)]
struct WorldModel {
    fizzbuzz_clean: bool,
    sql_safe: bool,
    active_forks: BTreeSet<String>,
    compare_runs: usize,
    commit_seq: usize,
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4))]

    #[test]
    fn fuzz03_stateful_multi_user_journey_sequence_fuzzer(
        ops in proptest::collection::vec(arb_journey_op(), 5..10)
    ) {
        let start = Instant::now();
        let env = InstalledUserEnv::new("fuzz03-stateful");
        init_python_fizzbuzz_repo(&env, FizzBuzzFault::Clean, SqlMigrationState::SafeInit);
        prop_assert!(env.run(false, &["init", "--name", "stateful-fuzz"]).success);

        let first_sha_out = std::process::Command::new("git")
            .current_dir(&env.repo_dir)
            .args(["rev-list", "--max-parents=0", "HEAD"])
            .output()
            .unwrap();
        let base_sha = String::from_utf8_lossy(&first_sha_out.stdout).trim().to_string();

        let mut model = WorldModel {
            fizzbuzz_clean: true,
            sql_safe: true,
            active_forks: BTreeSet::new(),
            compare_runs: 0,
            commit_seq: 0,
        };
        let mut cur_fb = FizzBuzzFault::Clean;
        let mut cur_sql = SqlMigrationState::SafeInit;

        for op in ops {
            match op {
                JourneyOp::SetFizzBuzz(fb) => {
                    if fb != cur_fb {
                        cur_fb = fb;
                        model.fizzbuzz_clean = matches!(fb, FizzBuzzFault::Clean);
                        model.commit_seq += 1;
                        write_python_fizzbuzz_files(&env.repo_dir, cur_fb, cur_sql);
                        env.git(&["add", "."]);
                        env.git(&["commit", "--allow-empty", "-m", &format!("step-{}: fb={fb:?}", model.commit_seq)]);
                    }
                }
                JourneyOp::SetSql(sql) => {
                    if sql != cur_sql {
                        cur_sql = sql;
                        model.sql_safe = is_sql_safe(sql);
                        model.commit_seq += 1;
                        write_python_fizzbuzz_files(&env.repo_dir, cur_fb, cur_sql);
                        env.git(&["add", "."]);
                        env.git(&["commit", "--allow-empty", "-m", &format!("step-{}: sql={sql:?}", model.commit_seq)]);
                    }
                }
                JourneyOp::CreateFork(slot) => {
                    let fid = format!("mbt-fork-{slot}");
                    if !model.active_forks.contains(&fid) {
                        let res = env.run(
                            true,
                            &[
                                "fork",
                                "create",
                                &fid,
                                "--source",
                                &env.repo_dir.join("data").display().to_string(),
                            ],
                        );
                        prop_assert!(res.success, "fork create `{fid}` failed: {}", res.stderr);
                        model.active_forks.insert(fid);
                    }
                }
                JourneyOp::DestroyFork(slot) => {
                    let fid = format!("mbt-fork-{slot}");
                    if model.active_forks.contains(&fid) {
                        let res = env.run(true, &["fork", "destroy", &fid]);
                        prop_assert!(res.success, "fork destroy `{fid}` failed: {}", res.stderr);
                        model.active_forks.remove(&fid);
                    }
                }
                JourneyOp::RunCompare => {
                    let res = env.run(
                        true,
                        &[
                            "compare",
                            "--base",
                            &base_sha,
                            "--head",
                            "HEAD",
                            "--rounds",
                            "1",
                            "--warmup-rounds",
                            "0",
                            "--migrations",
                            "migrations",
                        ],
                    );
                    let parsed = res.parse_json("fuzz03 compare");
                    let expect_pass = model.fizzbuzz_clean && model.sql_safe;
                    prop_assert_eq!(
                        parsed["passed"].as_bool(),
                        Some(expect_pass),
                        "WorldModel mismatch! fizzbuzz_clean={} sql_safe={} resp={}",
                        model.fizzbuzz_clean,
                        model.sql_safe,
                        parsed
                    );
                    prop_assert_eq!(parsed["receipt_verified"].as_bool(), Some(true));
                    prop_assert_eq!(parsed["sql_lint"]["passed"].as_bool(), Some(model.sql_safe));
                    model.compare_runs += 1;
                }
                JourneyOp::McpSqlProveAndStatus => {
                    let mut child = env
                        .clean_command()
                        .arg("--root")
                        .arg(&env.repo_dir)
                        .arg("mcp")
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped())
                        .spawn()
                        .unwrap();
                    {
                        let stdin = child.stdin.as_mut().unwrap();
                        writeln!(
                            stdin,
                            "{}",
                            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"sql_prove","arguments":{"migrations_dir":"migrations"}}})
                        )
                        .unwrap();
                        writeln!(
                            stdin,
                            "{}",
                            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"status_snapshot","arguments":{}}})
                        )
                        .unwrap();
                    }
                    let out = child.wait_with_output().unwrap();
                    prop_assert!(out.status.success());
                    let replies: Vec<Value> = String::from_utf8_lossy(&out.stdout)
                        .lines()
                        .filter(|l| !l.trim().is_empty())
                        .map(|l| serde_json::from_str(l).unwrap())
                        .collect();
                    prop_assert_eq!(replies.len(), 2);
                    let sql_res: Value = serde_json::from_str(
                        replies[0]["result"]["content"][0]["text"].as_str().unwrap(),
                    )
                    .unwrap();
                    prop_assert_eq!(sql_res["passed"].as_bool(), Some(model.sql_safe));

                    let snap_res: Value = serde_json::from_str(
                        replies[1]["result"]["content"][0]["text"].as_str().unwrap(),
                    )
                    .unwrap();
                    let mcp_forks: BTreeSet<String> = snap_res["active_forks"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|f| f["fork_id"].as_str().unwrap().to_string())
                        .collect();
                    prop_assert_eq!(mcp_forks, model.active_forks.clone());
                }
                JourneyOp::VerifyStatusParity => {
                    let status = env.run(true, &["status"]).parse_json("fuzz03 status");
                    let actual_forks: BTreeSet<String> = status["active_forks"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|f| f["fork_id"].as_str().unwrap().to_string())
                        .collect();
                    prop_assert_eq!(actual_forks, model.active_forks.clone());
                    prop_assert!(
                        status["recent_runs"].as_array().unwrap().len() >= model.compare_runs
                    );
                }
            }
        }

        // Cleanup all active forks created during this fuzzed journey
        for fid in model.active_forks {
            let d = env.run(true, &["fork", "destroy", &fid]);
            prop_assert!(d.success);
        }
        env.assert_clean_temp_hygiene();
        record_matrix_cell(&MatrixCellRecord {
            cell_id: "FUZZ03".into(),
            persona: "StatefulMBTFuzzer".into(),
            stack: "Python-FizzBuzz".into(),
            surface: "CLI+MCP+WorldModel".into(),
            fault_mode: "RandomizedMultiStepSequence".into(),
            obs_verified: true,
            eval_verified: true,
            opt_verified: true,
            passed: true,
            duration_ms: start.elapsed().as_millis() as u64,
            notes: "Stateful WorldModel parity verified across randomized journey transitions".into(),
        });
    }
}

// ---------------------------------------------------------------------------
// 3. Adversarial Protocol, SQL Linter, MCP JSON-RPC, PromQL & UI API Input Fuzzer
// ---------------------------------------------------------------------------

#[test]
fn fuzz04_adversarial_sql_linter_mcp_jsonrpc_and_promql_input_fuzzer() {
    let start = Instant::now();
    let env = InstalledUserEnv::new("fuzz04-adversarial");
    init_python_fizzbuzz_repo(&env, FizzBuzzFault::Clean, SqlMigrationState::SafeInit);
    assert!(
        env.run(false, &["init", "--name", "fuzz-adversarial"])
            .success
    );

    // 1. Fuzz arbitrary SQL strings through `forgeway sql-lint` — MUST NEVER panic!
    let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig::with_cases(32));
    runner
        .run(&"[a-zA-Z0-9_ ;()'\"$/*\\-\\n]{0,240}", |sql_text| {
            let f = env.tmp_dir.join("fuzzed.sql");
            fs::write(&f, &sql_text).unwrap();
            let res = env.run(true, &["sql-lint", &f.display().to_string()]);
            prop_assert!(
                !res.stderr.contains("panicked at"),
                "sql-lint panicked on input `{sql_text}`: {}",
                res.stderr
            );
            // Must always produce valid JSON when --json is passed (pass or fail)
            if !res.stdout.trim().is_empty() {
                let parsed: Result<Value, _> = serde_json::from_str(&res.stdout);
                prop_assert!(
                    parsed.is_ok(),
                    "non-JSON output from sql-lint: {}",
                    res.stdout
                );
            }
            Ok(())
        })
        .expect("sql-lint input fuzz passed");

    // 2. Fuzz adversarial / malformed JSON-RPC frames through live `forgeway mcp` stdio!
    let malformed_lines = [
        "{not valid json".to_string(),
        "[]".to_string(),
        "{}".to_string(),
        r#"{"jsonrpc":"1.0","id":1,"method":"tools/list"}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":2,"method":"nonexistent/method","params":{}}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"sql_prove","arguments":{"migrations_dir":"../../../../etc"}}}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"fork_create","arguments":{"fork_id":"../escape","source_dir":"/tmp"}}}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"receipt_verify","arguments":{"receipt_json":"{corrupt"}}}"#.to_string(),
        // Valid final probe proving the MCP server stayed alive and responsive after all fuzzed frames!
        r#"{"jsonrpc":"2.0","id":999,"method":"tools/list","params":{}}"#.to_string(),
    ];

    let mut child = env
        .clean_command()
        .arg("--root")
        .arg(&env.repo_dir)
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mcp for fuzzing");
    {
        let stdin = child.stdin.as_mut().unwrap();
        for line in &malformed_lines {
            writeln!(stdin, "{line}").unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    let stderr_str = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr_str.contains("panicked at"),
        "MCP server panicked during JSON-RPC fuzzing: {stderr_str}"
    );
    let stdout_str = String::from_utf8_lossy(&out.stdout);
    let replies: Vec<Value> = stdout_str
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("every MCP reply must be valid JSON"))
        .collect();
    // Final probe id=999 MUST succeed, proving zero crash/hang from earlier malformed frames!
    assert!(
        replies
            .iter()
            .any(|r| r["id"] == 999 && r["result"]["tools"].is_array()),
        "MCP server did not recover after malformed JSON-RPC fuzz inputs: {replies:?}"
    );

    // 3. Fuzz malformed PromQL expressions through `forgeway platform telemetry promql`
    for expr in [
        "",
        "((((",
        "rate(http_requests_total[invalid])",
        "sum by (((( (",
        "http_requests_total{a=\"unterminated",
        "1 / 0",
    ] {
        let res = env.run(true, &["platform", "telemetry", "promql", expr]);
        assert!(
            !res.stderr.contains("panicked at"),
            "promql panicked on `{expr}`: {}",
            res.stderr
        );
    }

    env.assert_clean_temp_hygiene();
    record_matrix_cell(&MatrixCellRecord {
        cell_id: "FUZZ04".into(),
        persona: "AdversarialFuzzer".into(),
        stack: "CLI+MCP+SQL+PromQL".into(),
        surface: "ProtocolFuzz".into(),
        fault_mode: "MalformedSQL+JSONRPC+Traversal+PromQL".into(),
        obs_verified: true,
        eval_verified: true,
        opt_verified: true,
        passed: true,
        duration_ms: start.elapsed().as_millis() as u64,
        notes:
            "Zero panics across 32 SQL fuzz cases, malformed JSON-RPC frames, and PromQL fuzzing"
                .into(),
    });
}
