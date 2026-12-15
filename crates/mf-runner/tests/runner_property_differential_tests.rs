use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::fs;
use std::net::SocketAddr;
use std::path::Path;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_gate::ReceiptSigner;
use mf_protocol::WorkflowJobRunReport;
use mf_runner::{
    evaluate_expression, evaluate_if_condition, execute_workflow_job, interpolate_string,
    parse_workflow_str, record_workflow_job_run, replay_recorded_workflow_job,
    topological_job_order, verify_slsa_provenance, EvalContext, IsolationRuntimeKind,
    IsolationRuntimeSpec, JobSpec, PinnedImageDigest, RecordedWorkflowBundle, RunnerError,
    SlsaInTotoStatement, StepSpec, WorkflowRecordRequest, WorkflowSpec, SLSA_PROVENANCE_V1_TYPE,
};
use proptest::prelude::*;
use serde_json::Value;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

fn escape_gha_single_quoted(s: &str) -> String {
    s.replace('\'', "''")
}

fn arb_safe_ascii_str() -> impl Strategy<Value = String> {
    proptest::collection::vec(prop_oneof![3 => 0x20u8..=0x7eu8, 1 => Just(b'\'')], 0..=24)
        .prop_map(|bytes| bytes.into_iter().map(char::from).collect())
}

#[derive(Debug, Clone)]
enum SimpleAtom {
    Null,
    Bool(bool),
    Int(i32),
    Str(String),
}

impl SimpleAtom {
    fn to_gha_literal(&self) -> String {
        match self {
            SimpleAtom::Null => "null".to_string(),
            SimpleAtom::Bool(b) => b.to_string(),
            SimpleAtom::Int(n) => n.to_string(),
            SimpleAtom::Str(s) => format!("'{}'", escape_gha_single_quoted(s)),
        }
    }
}

fn arb_simple_atom() -> impl Strategy<Value = SimpleAtom> {
    prop_oneof![
        Just(SimpleAtom::Null),
        any::<bool>().prop_map(SimpleAtom::Bool),
        (-500i32..=500i32).prop_map(SimpleAtom::Int),
        arb_safe_ascii_str().prop_map(SimpleAtom::Str),
    ]
}

fn make_noop_job(needs: Vec<String>) -> JobSpec {
    JobSpec {
        runs_on: "ubuntu-latest".to_string(),
        needs,
        if_cond: None,
        env: BTreeMap::new(),
        steps: vec![StepSpec {
            id: Some("noop".to_string()),
            name: Some("noop".to_string()),
            if_cond: None,
            run: Some("true".to_string()),
            uses: None,
            env: BTreeMap::new(),
            continue_on_error: false,
        }],
    }
}

/// Strategy generating a valid acyclic workflow graph with randomly permuted job IDs
/// so alphabetical ordering does not coincide with topological ordering.
fn arb_acyclic_dag() -> impl Strategy<Value = (usize, Vec<usize>, Vec<(usize, usize)>)> {
    (1usize..=10usize).prop_flat_map(|n| {
        let perm = Just((0..n).collect::<Vec<_>>()).prop_shuffle();
        let max_edges = n * (n.saturating_sub(1)) / 2;
        let edge_flags = proptest::collection::vec(any::<bool>(), max_edges);
        (Just(n), perm, edge_flags).prop_map(|(n, perm, flags)| {
            let mut edges = Vec::new();
            let mut idx = 0usize;
            for i in 0..n {
                for j in (i + 1)..n {
                    if flags[idx] {
                        // Node at topological rank `j` needs node at rank `i` (i < j => acyclic).
                        edges.push((j, i));
                    }
                    idx += 1;
                }
            }
            (n, perm, edges)
        })
    })
}

/// Strategy generating a workflow graph guaranteed to contain at least one directed cycle
/// (either a self-loop or a cycle of length 2..=n).
fn arb_cyclic_graph() -> impl Strategy<Value = WorkflowSpec> {
    (1usize..=8usize).prop_flat_map(|n| {
        let perm = Just((0..n).collect::<Vec<_>>()).prop_shuffle();
        let extra_flags = proptest::collection::vec(any::<bool>(), n * n);
        let cycle_len_strat = 1usize..=n;
        let cycle_start_strat = 0usize..n;
        (
            Just(n),
            perm,
            extra_flags,
            cycle_len_strat,
            cycle_start_strat,
        )
            .prop_map(|(n, perm, extra_flags, cycle_len, cycle_start)| {
                let names: Vec<String> =
                    perm.iter().map(|label| format!("job_{label:02}")).collect();
                let mut needs_map: Vec<BTreeSet<String>> = vec![BTreeSet::new(); n];

                // Add arbitrary background edges.
                for i in 0..n {
                    for j in 0..n {
                        if i != j && extra_flags[i * n + j] && i > j {
                            needs_map[i].insert(names[j].clone());
                        }
                    }
                }

                // Inject a guaranteed cycle:
                // cycle_nodes[0] -> cycle_nodes[1] -> ... -> cycle_nodes[k-1] -> cycle_nodes[0]
                let cycle_nodes: Vec<usize> = (0..cycle_len)
                    .map(|offset| (cycle_start + offset) % n)
                    .collect();
                for pos in 0..cycle_len {
                    let from = cycle_nodes[pos];
                    let to = cycle_nodes[(pos + 1) % cycle_len];
                    needs_map[from].insert(names[to].clone());
                }

                let mut jobs = BTreeMap::new();
                for i in 0..n {
                    jobs.insert(
                        names[i].clone(),
                        make_noop_job(needs_map[i].iter().cloned().collect()),
                    );
                }

                WorkflowSpec {
                    name: "cyclic-prop-workflow".to_string(),
                    env: BTreeMap::new(),
                    jobs,
                }
            })
    })
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 96,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn expr_boolean_truth_tables_and_de_morgan_invariants(
        a in any::<bool>(),
        b in any::<bool>(),
        c in any::<bool>(),
    ) {
        let ctx = EvalContext::default();

        // Truth tables for !, &&, ||
        prop_assert_eq!(
            evaluate_if_condition(&format!("!{a}"), &ctx).unwrap(),
            !a
        );
        prop_assert_eq!(
            evaluate_if_condition(&format!("!!{a}"), &ctx).unwrap(),
            a
        );
        prop_assert_eq!(
            evaluate_if_condition(&format!("${{{{ {a} && {b} }}}}"), &ctx).unwrap(),
            a && b
        );
        prop_assert_eq!(
            evaluate_if_condition(&format!("${{{{ {a} || {b} }}}}"), &ctx).unwrap(),
            a || b
        );

        // De Morgan's laws:
        // !(a && b) == (!a || !b)
        // !(a || b) == (!a && !b)
        let lhs_and = evaluate_if_condition(&format!("!({a} && {b})"), &ctx).unwrap();
        let rhs_and = evaluate_if_condition(&format!("(!{a} || !{b})"), &ctx).unwrap();
        prop_assert_eq!(lhs_and, rhs_and);
        prop_assert_eq!(lhs_and, !(a && b));

        let lhs_or = evaluate_if_condition(&format!("!({a} || {b})"), &ctx).unwrap();
        let rhs_or = evaluate_if_condition(&format!("(!{a} && !{b})"), &ctx).unwrap();
        prop_assert_eq!(lhs_or, rhs_or);
        prop_assert_eq!(lhs_or, !(a || b));

        // Distributivity & associativity with 3 booleans
        let dist_l = evaluate_if_condition(&format!("{a} && ({b} || {c})"), &ctx).unwrap();
        let dist_r = evaluate_if_condition(&format!("({a} && {b}) || ({a} && {c})"), &ctx).unwrap();
        prop_assert_eq!(dist_l, dist_r);
        prop_assert_eq!(dist_l, a && (b || c));
    }

    #[test]
    fn expr_equality_reflexivity_symmetry_and_negation(
        x in arb_simple_atom(),
        y in arb_simple_atom(),
    ) {
        let ctx = EvalContext::default();
        let xs = x.to_gha_literal();
        let ys = y.to_gha_literal();

        // Reflexivity: x == x is always true, x != x is always false
        prop_assert_eq!(
            evaluate_expression(&format!("{xs} == {xs}"), &ctx).unwrap(),
            Value::Bool(true)
        );
        prop_assert_eq!(
            evaluate_expression(&format!("{xs} != {xs}"), &ctx).unwrap(),
            Value::Bool(false)
        );

        // Symmetry: (x == y) == (y == x) and (x != y) == (y != x)
        let eq_xy = evaluate_expression(&format!("{xs} == {ys}"), &ctx).unwrap();
        let eq_yx = evaluate_expression(&format!("{ys} == {xs}"), &ctx).unwrap();
        let ne_xy = evaluate_expression(&format!("{xs} != {ys}"), &ctx).unwrap();
        let ne_yx = evaluate_expression(&format!("{ys} != {xs}"), &ctx).unwrap();

        prop_assert_eq!(&eq_xy, &eq_yx);
        prop_assert_eq!(&ne_xy, &ne_yx);
        prop_assert_eq!(
            eq_xy.as_bool().unwrap(),
            !ne_xy.as_bool().unwrap()
        );
    }

    #[test]
    fn expr_string_predicates_match_rust_case_insensitive_str_semantics(
        haystack in arb_safe_ascii_str(),
        needle in arb_safe_ascii_str(),
    ) {
        // Test both via literal syntax and via context inputs.
        let mut ctx = EvalContext::default();
        ctx.inputs.insert("haystack".to_string(), haystack.clone());
        ctx.inputs.insert("needle".to_string(), needle.clone());

        let expected_contains = haystack.to_lowercase().contains(&needle.to_lowercase());
        let expected_starts = haystack.to_lowercase().starts_with(&needle.to_lowercase());
        let expected_ends = haystack.to_lowercase().ends_with(&needle.to_lowercase());

        prop_assert_eq!(
            evaluate_expression("contains(inputs.haystack, inputs.needle)", &ctx).unwrap(),
            Value::Bool(expected_contains)
        );
        prop_assert_eq!(
            evaluate_expression("startsWith(inputs.haystack, inputs.needle)", &ctx).unwrap(),
            Value::Bool(expected_starts)
        );
        prop_assert_eq!(
            evaluate_expression("endsWith(inputs.haystack, inputs.needle)", &ctx).unwrap(),
            Value::Bool(expected_ends)
        );

        let lit_h = format!("'{}'", escape_gha_single_quoted(&haystack));
        let lit_n = format!("'{}'", escape_gha_single_quoted(&needle));
        prop_assert_eq!(
            evaluate_expression(&format!("contains({lit_h}, {lit_n})"), &ctx).unwrap(),
            Value::Bool(expected_contains)
        );
        prop_assert_eq!(
            evaluate_expression(&format!("startsWith({lit_h}, {lit_n})"), &ctx).unwrap(),
            Value::Bool(expected_starts)
        );
        prop_assert_eq!(
            evaluate_expression(&format!("endsWith({lit_h}, {lit_n})"), &ctx).unwrap(),
            Value::Bool(expected_ends)
        );
    }

    #[test]
    fn expr_evaluator_and_interpolator_never_panic_on_arbitrary_fuzz_inputs(
        raw in ".*"
    ) {
        let mut ctx = EvalContext::default();
        ctx.env.insert("FOO".to_string(), "bar".to_string());
        ctx.inputs.insert("x".to_string(), "42".to_string());

        let _ = evaluate_expression(&raw, &ctx);
        let _ = evaluate_if_condition(&raw, &ctx);
        let _ = interpolate_string(&raw, &ctx);

        let wrapped = format!("${{{{ {raw} }}}}");
        let _ = evaluate_expression(&wrapped, &ctx);
        let _ = interpolate_string(&wrapped, &ctx);
    }

    #[test]
    fn workflow_dag_topological_order_respects_all_dependencies_deterministically(
        (n, perm, edges) in arb_acyclic_dag()
    ) {
        let names: Vec<String> = perm.iter().map(|label| format!("job_{label:02}")).collect();
        let mut needs_by_node: Vec<Vec<String>> = vec![Vec::new(); n];
        for &(dependent, dependency) in &edges {
            needs_by_node[dependent].push(names[dependency].clone());
        }

        let mut jobs = BTreeMap::new();
        for i in 0..n {
            jobs.insert(names[i].clone(), make_noop_job(needs_by_node[i].clone()));
        }
        let spec = WorkflowSpec {
            name: "acyclic-prop-workflow".to_string(),
            env: BTreeMap::new(),
            jobs,
        };

        let order_1 = topological_job_order(&spec).expect("acyclic DAG must succeed");
        let order_2 = topological_job_order(&spec).expect("topological order must be deterministic");
        prop_assert_eq!(&order_1, &order_2);
        prop_assert_eq!(order_1.len(), n);

        let mut pos_map = BTreeMap::new();
        for (idx, job_id) in order_1.iter().enumerate() {
            prop_assert!(pos_map.insert(job_id.clone(), idx).is_none());
        }
        prop_assert_eq!(pos_map.len(), n);

        for (job_id, job) in &spec.jobs {
            let job_pos = pos_map[job_id];
            for dep in &job.needs {
                let dep_pos = pos_map[dep];
                prop_assert!(
                    dep_pos < job_pos,
                    "dependency `{dep}` (pos {dep_pos}) must precede `{job_id}` (pos {job_pos})"
                );
            }
        }
    }

    #[test]
    fn workflow_dag_always_rejects_any_graph_containing_a_cycle(
        spec in arb_cyclic_graph()
    ) {
        let res = topological_job_order(&spec);
        prop_assert!(
            matches!(res, Err(RunnerError::WorkflowDag(_))),
            "expected WorkflowDag error for cyclic graph, got: {res:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Differential Tests: Live execute_workflow_job vs. record + offline replay
// ---------------------------------------------------------------------------

struct UpstreamServerHandle {
    addr: SocketAddr,
    stop_tx: Option<oneshot::Sender<()>>,
    join_handle: Option<tokio::task::JoinHandle<()>>,
}

impl UpstreamServerHandle {
    async fn stop(mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            let _ = jh.await;
        }
    }
}

async fn spawn_local_upstream(
    routes: BTreeMap<String, (StatusCode, &'static str, &'static str)>,
) -> UpstreamServerHandle {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local upstream");
    let addr = listener.local_addr().expect("upstream local_addr");
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();

    let join_handle = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else { break };
                    let io = TokioIo::new(stream);
                    let routes = routes.clone();
                    tokio::spawn(async move {
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let routes = routes.clone();
                            async move {
                                let path = req.uri().path().to_string();
                                let resp = if let Some((status, ct, body)) = routes.get(&path) {
                                    Response::builder()
                                        .status(*status)
                                        .header("content-type", *ct)
                                        .body(Full::new(Bytes::from_static(body.as_bytes())))
                                        .unwrap()
                                } else {
                                    Response::builder()
                                        .status(StatusCode::NOT_FOUND)
                                        .header("content-type", "application/json")
                                        .body(Full::new(Bytes::from_static(br#"{"error":"not_found"}"#)))
                                        .unwrap()
                                };
                                Ok::<_, Infallible>(resp)
                            }
                        });
                        let _ = http1::Builder::new().serve_connection(io, svc).await;
                    });
                }
            }
        }
    });

    UpstreamServerHandle {
        addr,
        stop_tx: Some(stop_tx),
        join_handle: Some(join_handle),
    }
}

fn extract_slsa_subject_statement(
    report: &WorkflowJobRunReport,
    signer: &ReceiptSigner,
) -> (String, BTreeMap<String, String>) {
    let dsse = report
        .slsa_provenance_dsse
        .as_ref()
        .expect("SLSA DSSE envelope must be present");
    assert!(
        verify_slsa_provenance(dsse, &signer.public_key_hex()).expect("verify SLSA signature"),
        "SLSA provenance signature must verify"
    );
    let payload = BASE64_STANDARD
        .decode(&dsse.payload_base64)
        .expect("decode SLSA payload");
    let stmt: SlsaInTotoStatement =
        serde_json::from_slice(&payload).expect("parse SLSA in-toto statement");
    assert_eq!(stmt.predicate_type, SLSA_PROVENANCE_V1_TYPE);
    assert_eq!(stmt.subject.len(), 1);
    (stmt.subject[0].name.clone(), stmt.subject[0].digest.clone())
}

fn assert_step_parity(label: &str, a: &WorkflowJobRunReport, b: &WorkflowJobRunReport) {
    assert_eq!(a.passed, b.passed, "{label}: job `passed` mismatch");
    assert_eq!(a.steps.len(), b.steps.len(), "{label}: step count mismatch");
    for (sa, sb) in a.steps.iter().zip(b.steps.iter()) {
        assert_eq!(sa.step_index, sb.step_index, "{label}: step_index mismatch");
        assert_eq!(sa.id, sb.id, "{label}: step id mismatch");
        assert_eq!(sa.name, sb.name, "{label}: step name mismatch");
        assert_eq!(
            sa.outcome, sb.outcome,
            "{label}: step `{}` outcome mismatch",
            sa.name
        );
        assert_eq!(
            sa.exit_code, sb.exit_code,
            "{label}: step `{}` exit_code mismatch",
            sa.name
        );
    }
}

async fn run_live_vs_record_vs_offline_replay_differential(
    scenario_name: &str,
    workflow_yaml: &str,
    job_id: &str,
    commit_sha: &str,
    upstream: UpstreamServerHandle,
    expected_passed: bool,
    workspace_check_files: &[&str],
) {
    let temp = tempfile::tempdir().expect("tempdir");
    let live_ws = temp.path().join("live-ws");
    let live_snaps = temp.path().join("live-snaps");
    let live_cache_dir = temp.path().join("live-cache");
    let rec_ws = temp.path().join("record-ws");
    let rec_snaps = temp.path().join("record-snaps");
    let bundle_path = temp.path().join("bundle.json");
    let replay_ws = temp.path().join("replay-ws");
    let replay_snaps = temp.path().join("replay-snaps");

    let signer = ReceiptSigner::from_seed_bytes([0x7Au8; 32]);
    let image_digest = PinnedImageDigest::from_manifest_bytes(scenario_name.as_bytes());
    let runtime =
        IsolationRuntimeSpec::new(IsolationRuntimeKind::HostCow, image_digest, 2, 2048, true)
            .expect("valid runtime spec");

    // 1. Live execution via `execute_workflow_job` (using local cache dir outside workspace).
    let mut live_spec = parse_workflow_str(workflow_yaml).expect("parse workflow");
    live_spec.env.insert(
        "MAKEFAST_CACHE_DIR".to_string(),
        live_cache_dir.display().to_string(),
    );
    let live_report = execute_workflow_job(
        &live_spec,
        job_id,
        &live_ws,
        &live_snaps,
        commit_sha,
        None,
        Some(&signer),
    )
    .await
    .expect("live execute_workflow_job");

    // 2. Recorded execution via `record_workflow_job_run` while upstream is live.
    let (record_report, bundle) = record_workflow_job_run(
        &WorkflowRecordRequest {
            workflow_yaml: workflow_yaml.to_string(),
            job_id: job_id.to_string(),
            commit_sha: commit_sha.to_string(),
            runtime,
            inputs: BTreeMap::new(),
            env: BTreeMap::new(),
            secrets: BTreeMap::new(),
            cache_entries: BTreeMap::new(),
            workspace_dir: rec_ws.clone(),
            snapshot_root: rec_snaps,
        },
        Some(&signer),
    )
    .await
    .expect("record_workflow_job_run");

    // Persist and reload bundle.
    bundle.save_to_file(&bundle_path).expect("save bundle");
    let loaded_bundle = RecordedWorkflowBundle::load_from_file(&bundle_path).expect("load bundle");

    // 3. Stop the upstream HTTP server completely and prove it is unreachable before replay.
    let dead_addr = upstream.addr;
    upstream.stop().await;
    assert!(
        TcpStream::connect(dead_addr).await.is_err(),
        "{scenario_name}: upstream HTTP server must be dead before offline replay"
    );

    // 4. Offline replay via `replay_recorded_workflow_job`.
    let replay_ver = replay_recorded_workflow_job(
        &loaded_bundle,
        &replay_ws,
        &replay_snaps,
        None,
        Some(&signer),
    )
    .await
    .expect("replay_recorded_workflow_job");

    // Verify expected pass/fail outcome across all three runs.
    assert_eq!(
        live_report.passed, expected_passed,
        "{scenario_name}: live passed mismatch"
    );
    assert_eq!(
        record_report.passed, expected_passed,
        "{scenario_name}: record passed mismatch"
    );
    assert_eq!(
        replay_ver.replay_report.passed, expected_passed,
        "{scenario_name}: replay passed mismatch"
    );

    // Verify replay verification flags.
    assert!(
        replay_ver.step_count_matched,
        "{scenario_name}: step_count_matched"
    );
    assert!(
        replay_ver.step_outcomes_matched,
        "{scenario_name}: step_outcomes_matched"
    );
    assert!(
        replay_ver.workspace_digest_matched,
        "{scenario_name}: workspace_digest_matched"
    );
    assert!(
        replay_ver.slsa_subject_digest_matched,
        "{scenario_name}: slsa_subject_digest_matched"
    );
    assert!(
        replay_ver.deterministic_match,
        "{scenario_name}: deterministic_match"
    );

    // Differential assertions across Live vs. Record vs. Offline Replay:
    assert_step_parity(
        &format!("{scenario_name} (live vs record)"),
        &live_report,
        &record_report,
    );
    assert_step_parity(
        &format!("{scenario_name} (live vs replay)"),
        &live_report,
        &replay_ver.replay_report,
    );

    if expected_passed {
        let (live_subj_name, live_subj_digest) =
            extract_slsa_subject_statement(&live_report, &signer);
        let (rec_subj_name, rec_subj_digest) =
            extract_slsa_subject_statement(&record_report, &signer);
        let (rep_subj_name, rep_subj_digest) =
            extract_slsa_subject_statement(&replay_ver.replay_report, &signer);

        assert_eq!(
            live_subj_name, rec_subj_name,
            "{scenario_name}: SLSA subject name (live vs record)"
        );
        assert_eq!(
            live_subj_name, rep_subj_name,
            "{scenario_name}: SLSA subject name (live vs replay)"
        );
        assert_eq!(
            live_subj_digest, rec_subj_digest,
            "{scenario_name}: SLSA subject digest (live vs record)"
        );
        assert_eq!(
            live_subj_digest, rep_subj_digest,
            "{scenario_name}: SLSA subject digest (live vs replay)"
        );
        assert_eq!(
            live_subj_digest.get("sha256").map(String::as_str),
            Some(replay_ver.recorded_workspace_sha256.as_str()),
            "{scenario_name}: live workspace SHA-256 must equal recorded workspace SHA-256"
        );
        assert_eq!(
            live_subj_digest.get("sha256").map(String::as_str),
            Some(replay_ver.replay_workspace_sha256.as_str()),
            "{scenario_name}: live workspace SHA-256 must equal replayed workspace SHA-256"
        );
    } else {
        assert!(
            live_report.slsa_provenance_dsse.is_none()
                && record_report.slsa_provenance_dsse.is_none()
                && replay_ver.replay_report.slsa_provenance_dsse.is_none(),
            "{scenario_name}: failed workflow runs must never mint signed SLSA provenance"
        );
    }

    for rel in workspace_check_files {
        assert_file_identical(scenario_name, rel, &live_ws, &rec_ws, &replay_ws);
    }
}

fn assert_file_identical(
    scenario: &str,
    rel: &str,
    live_ws: &Path,
    rec_ws: &Path,
    replay_ws: &Path,
) {
    let live_bytes = fs::read(live_ws.join(rel)).expect("read live artifact");
    let rec_bytes = fs::read(rec_ws.join(rel)).expect("read recorded artifact");
    let rep_bytes = fs::read(replay_ws.join(rel)).expect("read replayed artifact");
    assert_eq!(live_bytes, rec_bytes, "{scenario}: `{rel}` live != record");
    assert_eq!(live_bytes, rep_bytes, "{scenario}: `{rel}` live != replay");
}

#[tokio::test]
async fn differential_live_vs_record_replay_passing_env_checkout_cache_artifacts_and_http() {
    let routes = BTreeMap::from([(
        "/v1/config".to_string(),
        (
            StatusCode::OK,
            "application/json",
            r#"{"feature":"deterministic-diff","version":7}"#,
        ),
    )]);
    let upstream = spawn_local_upstream(routes).await;
    let config_url = format!("http://{}/v1/config", upstream.addr);

    let workflow_yaml = format!(
        r#"
name: Differential Passing Pipeline
env:
  WF_STAGE: staging
  SHARED_PREFIX: mf-diff
jobs:
  build:
    runs-on: ubuntu-latest
    env:
      JOB_TAG: ${{{{ env.SHARED_PREFIX }}}}-${{{{ env.WF_STAGE }}}}
    steps:
      - id: checkout
        name: Checkout repository
        uses: actions/checkout@v4
      - id: generate-and-fetch
        name: Propagate env and fetch upstream config
        env:
          STEP_LABEL: step-one
        run: |
          mkdir -p out cache-payload
          printf "stage=${{{{ env.WF_STAGE }}}}\ntag=${{{{ env.JOB_TAG }}}}\nstep=${{{{ env.STEP_LABEL }}}}\nsha=${{{{ github.sha }}}}\n" > out/env.txt
          curl -sS -f "{config_url}" > out/upstream.json
          printf "cached-build-blob-v7" > cache-payload/blob.dat
      - id: cache-save
        name: Save cache entry
        uses: actions/cache/save@v4
        env:
          INPUT_KEY: diff-cache-key-v1
          INPUT_PATH: cache-payload/blob.dat
      - id: wipe-cache-payload
        name: Wipe local cache payload before restore
        run: |
          rm -rf cache-payload
      - id: cache-restore
        name: Restore cache entry
        uses: actions/cache@v4
        env:
          INPUT_KEY: diff-cache-key-v1
          INPUT_PATH: cache-payload/blob.dat
      - id: upload-out
        name: Upload build artifacts
        uses: actions/upload-artifact@v4
        env:
          INPUT_NAME: diff-bundle
          INPUT_PATH: out
      - id: download-out
        name: Download build artifacts
        uses: actions/download-artifact@v4
        env:
          INPUT_NAME: diff-bundle
          INPUT_PATH: downloaded-out
      - id: verify-all
        name: Summarize outputs
        if: ${{{{ steps.download-out.outcome == 'success' && contains(env.JOB_TAG, 'staging') }}}}
        run: |
          cat cache-payload/blob.dat downloaded-out/env.txt downloaded-out/upstream.json > out/final-digest-input.txt
"#
    );

    run_live_vs_record_vs_offline_replay_differential(
        "passing-full-pipeline",
        &workflow_yaml,
        "build",
        "11223344556677889900aabbccddeeff11223344",
        upstream,
        true,
        &[
            "out/env.txt",
            "out/upstream.json",
            "cache-payload/blob.dat",
            "downloaded-out/env.txt",
            "downloaded-out/upstream.json",
            "out/final-digest-input.txt",
        ],
    )
    .await;
}

#[tokio::test]
async fn differential_live_vs_record_replay_failing_step_with_recovery_diagnostics() {
    let routes = BTreeMap::from([(
        "/v1/check".to_string(),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            "application/json",
            r#"{"status":"degraded","retryable":false}"#,
        ),
    )]);
    let upstream = spawn_local_upstream(routes).await;
    let check_url = format!("http://{}/v1/check", upstream.addr);

    let workflow_yaml = format!(
        r#"
name: Differential Failing Pipeline
env:
  SERVICE_ENV: prod-canary
jobs:
  verify:
    runs-on: ubuntu-latest
    steps:
      - id: checkout
        name: Checkout repo
        uses: actions/checkout@v4
      - id: upstream-check
        name: Call upstream health endpoint and fail on non-200
        run: |
          mkdir -p diag
          CODE=$(curl -sS -o diag/body.json -w "%{{http_code}}" "{check_url}")
          printf "%s" "$CODE" > diag/http_code.txt
          if [ "$CODE" != "200" ]; then
            exit 23
          fi
      - id: unreachable-step
        name: Should be skipped after failure
        run: |
          echo "unexpected" > diag/should-not-exist.txt
      - id: failure-diag
        name: Collect failure diagnostic artifact
        if: failure()
        run: |
          printf "env=${{{{ env.SERVICE_ENV }}}}|code=%s" "$(cat diag/http_code.txt)" > diag/failure-summary.txt
      - id: upload-diag
        name: Upload failure diagnostics
        if: always()
        uses: actions/upload-artifact@v4
        env:
          INPUT_NAME: failure-diag
          INPUT_PATH: diag
"#
    );

    run_live_vs_record_vs_offline_replay_differential(
        "failing-http-503-pipeline",
        &workflow_yaml,
        "verify",
        "fedcba9876543210fedcba9876543210fedcba98",
        upstream,
        false,
        &[
            "diag/body.json",
            "diag/http_code.txt",
            "diag/failure-summary.txt",
            ".makefast-artifacts/failure-diag/failure-summary.txt",
        ],
    )
    .await;
}
