use std::collections::BTreeMap;
use std::fs;
use std::net::SocketAddr;

use base64::engine::general_purpose::{STANDARD as BASE64_STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use bytes::Bytes;
use http::{header, Method, Request, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use mf_gate::ReceiptSigner;
use mf_protocol::{sha256_hex, ProtocolError};
use mf_runner::{
    evaluate_expression, evaluate_if_condition, execute_workflow_job, interpolate_string,
    parse_workflow_str, start_actions_standin_server, topological_job_order, verify_oidc_jwt,
    verify_slsa_provenance, EvalContext, JwksDocument, OidcTokenResponse, RunnerError,
    SlsaInTotoStatement, MAX_CACHE_BODY_BYTES, SLSA_PROVENANCE_V1_TYPE,
};
use serde_json::{json, Value};
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// 1. `${{ ... }}` Expression Evaluator Tests
// ---------------------------------------------------------------------------

#[test]
fn evaluates_literals_operators_dereferences_and_string_comparisons() {
    let mut ctx = EvalContext {
        github: json!({
            "ref_name": "Main",
            "event_name": "pull_request",
            "run_number": 42,
        }),
        env: BTreeMap::from([
            ("DEPLOY_ENV".to_string(), "staging".to_string()),
            ("RETRIES".to_string(), "3".to_string()),
        ]),
        inputs: BTreeMap::from([("dry-run".to_string(), "false".to_string())]),
        matrix: json!({
            "os": "ubuntu-24.04",
            "rust": ["1.80", "nightly"],
        }),
        needs: BTreeMap::from([("lint-check".to_string(), "success".to_string())]),
        steps: BTreeMap::from([("compile".to_string(), "success".to_string())]),
        job_status: "success".to_string(),
        workspace_root: None,
    };

    // Single-quoted escaped strings, numbers, booleans, null.
    assert_eq!(
        evaluate_expression("'it''s ''makefast'''", &ctx).unwrap(),
        json!("it's 'makefast'")
    );
    assert_eq!(evaluate_expression("null", &ctx).unwrap(), Value::Null);
    assert_eq!(
        evaluate_expression("true && !false", &ctx).unwrap(),
        json!(true)
    );
    assert_eq!(
        evaluate_expression("-5 < 0 && 0x10 == 16 && 3.5 >= 3.5", &ctx).unwrap(),
        json!(true)
    );

    // Case-insensitive string equality & inequality per GHA semantics.
    assert!(evaluate_if_condition("github.ref_name == 'main'", &ctx).unwrap());
    assert!(evaluate_if_condition("${{ github.ref_name != 'develop' }}", &ctx).unwrap());
    assert!(!evaluate_if_condition("null == false", &ctx).unwrap());
    assert!(!evaluate_if_condition("null == ''", &ctx).unwrap());
    assert!(evaluate_if_condition("null == env.NON_EXISTENT", &ctx).unwrap());

    // Bracket & dot dereferencing including hyphenated identifiers and array indices.
    assert_eq!(
        evaluate_expression("matrix['os']", &ctx).unwrap(),
        json!("ubuntu-24.04")
    );
    assert_eq!(
        evaluate_expression("matrix.rust[1]", &ctx).unwrap(),
        json!("nightly")
    );
    assert!(evaluate_if_condition(
        "needs.lint-check == 'success' && needs.lint-check.result == 'success' && steps.compile.outcome == 'success'",
        &ctx
    )
    .unwrap());

    // Numeric string coercion & logical coalescing.
    assert!(evaluate_if_condition("env.RETRIES > 2 && github.run_number <= 100", &ctx).unwrap());
    assert_eq!(
        evaluate_expression("env.MISSING || 'fallback-tag'", &ctx).unwrap(),
        json!("fallback-tag")
    );

    // Status functions: success(), failure(), always(), cancelled().
    assert!(
        evaluate_if_condition("success() && !failure() && !cancelled() && always()", &ctx).unwrap()
    );
    ctx.job_status = "failure".to_string();
    assert!(evaluate_if_condition("failure() && !success() && always()", &ctx).unwrap());
    ctx.job_status = "cancelled".to_string();
    assert!(evaluate_if_condition("cancelled() && !failure() && always()", &ctx).unwrap());
}

#[test]
fn evaluates_builtin_functions_and_hashfiles_with_traversal_protection() {
    let ws = TempDir::new().expect("temp workspace");
    fs::write(ws.path().join("Cargo.lock"), b"lockfile-v1-bytes").unwrap();
    fs::create_dir_all(ws.path().join("crates/app")).unwrap();
    fs::write(
        ws.path().join("crates/app/Cargo.toml"),
        b"[package]\nname = \"app\"\n",
    )
    .unwrap();
    fs::write(ws.path().join("crates/app/ignore.toml"), b"ignored").unwrap();

    let ctx = EvalContext {
        github: json!({
            "labels": ["safe-to-test", "Automerge"],
        }),
        env: BTreeMap::from([(
            "CONFIG_JSON".to_string(),
            r#"{"region":"eu-central-1","replicas":3}"#.to_string(),
        )]),
        matrix: json!({"os": "macos-15", "arch": "arm64"}),
        workspace_root: Some(ws.path().to_path_buf()),
        ..Default::default()
    };

    // contains (array & substring, case-insensitive), startsWith, endsWith.
    assert!(evaluate_if_condition("contains(github.labels, 'automerge')", &ctx).unwrap());
    assert!(evaluate_if_condition("contains('MakeFast Runner', 'runner')", &ctx).unwrap());
    assert!(evaluate_if_condition("startsWith(matrix.os, 'MACOS-')", &ctx).unwrap());
    assert!(evaluate_if_condition("endsWith(matrix.arch, '64')", &ctx).unwrap());

    // format, toJSON, fromJSON.
    assert_eq!(
        evaluate_expression(
            "format('{0}-{1}-{{literal}}', matrix.os, matrix.arch)",
            &ctx
        )
        .unwrap(),
        json!("macos-15-arm64-{literal}")
    );
    assert_eq!(
        evaluate_expression("fromJSON(env.CONFIG_JSON).region", &ctx).unwrap(),
        json!("eu-central-1")
    );
    assert_eq!(
        evaluate_expression("fromJSON(toJSON(matrix)).arch", &ctx).unwrap(),
        json!("arm64")
    );

    // hashFiles: single file, multi-file glob + negation, non-existent, sensitivity, traversal error.
    let lock_hash = evaluate_expression("hashFiles('Cargo.lock')", &ctx)
        .unwrap()
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(lock_hash.len(), 64);
    assert_eq!(lock_hash, sha256_hex(b"lockfile-v1-bytes"));

    fs::write(ws.path().join("Cargo.lock"), b"lockfile-v2-bytes").unwrap();
    let updated_lock_hash = evaluate_expression("hashFiles('Cargo.lock')", &ctx)
        .unwrap()
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(lock_hash, updated_lock_hash);

    let glob_hash = evaluate_expression("hashFiles('**/*.toml', '!crates/app/ignore.toml')", &ctx)
        .unwrap()
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(glob_hash.len(), 64);

    assert_eq!(
        evaluate_expression("hashFiles('does-not-exist.lock')", &ctx).unwrap(),
        json!("")
    );
    assert!(evaluate_expression("hashFiles('../outside.txt')", &ctx).is_err());

    // String interpolation including `}}` inside single-quoted string literals + `format` `}}` unescaping.
    let rendered = interpolate_string(
        "cache-${{ matrix.os }}-${{ 'raw}}brace' }}-${{ format('k}}v-{0}', fromJSON(env.CONFIG_JSON).replicas) }}",
        &ctx,
    )
    .unwrap();
    assert_eq!(rendered, "cache-macos-15-raw}}brace-k}v-3");
}

// ---------------------------------------------------------------------------
// 2. Workflow YAML/JSON Parser & Topological DAG Scheduler Tests
// ---------------------------------------------------------------------------

#[test]
fn parses_yaml_and_json_workflows_and_orders_dag_deterministically() {
    let yaml = r#"
---
name: Makefast CI Pipeline
on:
  push:
    branches: [main]
  pull_request:

env:
  CARGO_TERM_COLOR: always
  RUST_BACKTRACE: 1

jobs:
  lint:
    runs-on: ubuntu-latest
    steps:
      - name: Checkout repository
        uses: actions/checkout@v4
      - id: fmt-clippy
        name: Run fmt and clippy
        run: |
          cargo fmt --check
          cargo clippy -- -D warnings

  unit-test:
    runs-on: ubuntu-latest
    needs: lint
    env:
      TEST_THREADS: "4"
    steps:
    - id: test
      name: Execute unit suite
      if: ${{ success() }}
      continue-on-error: false
      run: |-
        echo "running tests"
        cargo test

  package:
    runs-on: ubuntu-latest
    needs: [lint, unit-test]
    if: github.ref == 'refs/heads/main'
    steps:
      - name: Build release archive
        run: cargo build --release
"#;

    let spec = parse_workflow_str(yaml).expect("valid YAML workflow");
    assert_eq!(spec.name, "Makefast CI Pipeline");
    assert_eq!(
        spec.env.get("RUST_BACKTRACE").map(String::as_str),
        Some("1")
    );
    assert_eq!(spec.jobs.len(), 3);

    let lint_job = &spec.jobs["lint"];
    assert_eq!(lint_job.runs_on, "ubuntu-latest");
    assert!(lint_job.needs.is_empty());
    assert_eq!(lint_job.steps.len(), 2);
    assert_eq!(
        lint_job.steps[0].uses.as_deref(),
        Some("actions/checkout@v4")
    );
    assert_eq!(
        lint_job.steps[1].run.as_deref(),
        Some("cargo fmt --check\ncargo clippy -- -D warnings\n")
    );

    let test_job = &spec.jobs["unit-test"];
    assert_eq!(test_job.needs, vec!["lint"]);
    assert_eq!(
        test_job.steps[0].run.as_deref(),
        Some("echo \"running tests\"\ncargo test")
    );

    let order = topological_job_order(&spec).expect("acyclic DAG");
    assert_eq!(order, vec!["lint", "unit-test", "package"]);

    // Roundtrip JSON workflow representation.
    let json_raw = serde_json::to_string_pretty(&spec).unwrap();
    let from_json = parse_workflow_str(&json_raw).expect("valid JSON workflow");
    assert_eq!(from_json, spec);
}

#[test]
fn rejects_missing_needs_and_dependency_cycles_in_workflow_dag() {
    let cyclic_yaml = r#"
name: Cyclic
jobs:
  a:
    runs-on: ubuntu-latest
    needs: c
    steps:
      - run: echo a
  b:
    runs-on: ubuntu-latest
    needs: a
    steps:
      - run: echo b
  c:
    runs-on: ubuntu-latest
    needs: b
    steps:
      - run: echo c
"#;
    let cyclic_spec = parse_workflow_str(cyclic_yaml).expect("parses YAML");
    let err = topological_job_order(&cyclic_spec).expect_err("must reject cycle");
    assert!(matches!(err, RunnerError::WorkflowDag(_)));

    let missing_dep_json = r#"{
        "name": "MissingDep",
        "jobs": {
            "deploy": {
                "runs-on": "ubuntu-latest",
                "needs": ["nonexistent-build"],
                "steps": [{ "run": "echo deploy" }]
            }
        }
    }"#;
    let missing_spec = parse_workflow_str(missing_dep_json).expect("parses JSON");
    let missing_err = topological_job_order(&missing_spec).expect_err("must reject missing dep");
    assert!(matches!(missing_err, RunnerError::WorkflowDag(_)));
}

// ---------------------------------------------------------------------------
// 3. Local Actions Stand-In Server (EdDSA OIDC + OKP JWKS + 16 MiB Cache) Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn standin_server_mints_eddsa_oidc_jwt_serves_okp_jwks_and_validates_cache() {
    let cache_dir = TempDir::new().expect("cache dir");
    let signer = ReceiptSigner::from_seed_bytes([0x42u8; 32]);
    let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();

    let handle = start_actions_standin_server(
        bind,
        cache_dir.path().to_path_buf(),
        signer.clone(),
        "acme/checkout".to_string(),
        "refs/heads/main".to_string(),
        "deadbeefcafe1234".to_string(),
    )
    .await
    .expect("start standin server");

    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();

    // 1. Unauthorized OIDC requests must be rejected with 401.
    let unauth_req = Request::builder()
        .method(Method::GET)
        .uri(format!(
            "{}/oidc/token?audience=sts.amazonaws.com",
            handle.base_url()
        ))
        .body(Full::new(Bytes::new()))
        .unwrap();
    let unauth_res = client.request(unauth_req).await.unwrap();
    assert_eq!(unauth_res.status(), StatusCode::UNAUTHORIZED);

    let wrong_tok_req = Request::builder()
        .method(Method::GET)
        .uri(format!(
            "{}/oidc/token?audience=sts.amazonaws.com",
            handle.base_url()
        ))
        .header(header::AUTHORIZATION, "Bearer wrong-token")
        .body(Full::new(Bytes::new()))
        .unwrap();
    let wrong_tok_res = client.request(wrong_tok_req).await.unwrap();
    assert_eq!(wrong_tok_res.status(), StatusCode::UNAUTHORIZED);

    // 2. Fetch JWKS and verify standard OKP Ed25519 structure.
    let jwks_req = Request::builder()
        .method(Method::GET)
        .uri(handle.jwks_url())
        .body(Full::new(Bytes::new()))
        .unwrap();
    let jwks_res = client.request(jwks_req).await.unwrap();
    assert_eq!(jwks_res.status(), StatusCode::OK);
    let jwks_bytes = jwks_res.into_body().collect().await.unwrap().to_bytes();
    let jwks: JwksDocument = serde_json::from_slice(&jwks_bytes).unwrap();
    assert_eq!(jwks.keys.len(), 1);
    assert_eq!(jwks.keys[0].kty, "OKP");
    assert_eq!(jwks.keys[0].crv, "Ed25519");
    assert_eq!(jwks.keys[0].alg, "EdDSA");
    assert_eq!(jwks.keys[0].kid, signer.key_id());

    // 3. Mint real Ed25519 OIDC JWT and verify claims + signature against JWKS.
    let oidc_req = Request::builder()
        .method(Method::GET)
        .uri(format!(
            "{}/oidc/token?audience=https%3A%2F%2Fsts.amazonaws.com",
            handle.base_url()
        ))
        .header(
            header::AUTHORIZATION,
            format!("Bearer {}", handle.runtime_token()),
        )
        .body(Full::new(Bytes::new()))
        .unwrap();
    let oidc_res = client.request(oidc_req).await.unwrap();
    assert_eq!(oidc_res.status(), StatusCode::OK);
    let oidc_bytes = oidc_res.into_body().collect().await.unwrap().to_bytes();
    let token_resp: OidcTokenResponse = serde_json::from_slice(&oidc_bytes).unwrap();
    assert_eq!(token_resp.value, token_resp.token);

    let claims = verify_oidc_jwt(&token_resp.value, &jwks, Some("https://sts.amazonaws.com"))
        .expect("valid EdDSA JWT");
    assert_eq!(claims["iss"], json!(handle.base_url()));
    assert_eq!(
        claims["sub"],
        json!("repo:acme/checkout:ref:refs/heads/main")
    );
    assert_eq!(claims["aud"], json!("https://sts.amazonaws.com"));
    assert_eq!(claims["repository"], json!("acme/checkout"));
    assert_eq!(claims["sha"], json!("deadbeefcafe1234"));
    assert!(claims["exp"].as_i64().unwrap() > claims["iat"].as_i64().unwrap());

    // Tampered JWT payload must fail verification.
    let segs: Vec<&str> = token_resp.value.split('.').collect();
    let tampered_claims =
        URL_SAFE_NO_PAD.encode(br#"{"sub":"repo:evil/repo:ref:refs/heads/main","exp":9999999999}"#);
    let forged_jwt = format!("{}.{}.{}", segs[0], tampered_claims, segs[2]);
    assert!(verify_oidc_jwt(&forged_jwt, &jwks, None).is_err());

    // 4. Cache PUT/GET roundtrip, key validation, and 16 MiB cap enforcement.
    let blob = Bytes::from_static(b"\x00\x01\x02makefast-cow-cache-artifact-v1\xff");
    let put_req = Request::builder()
        .method(Method::PUT)
        .uri(format!("{}/cargo_target-v1.tar.zst", handle.cache_url()))
        .body(Full::new(blob.clone()))
        .unwrap();
    let put_res = client.request(put_req).await.unwrap();
    assert_eq!(put_res.status(), StatusCode::CREATED);

    let get_req = Request::builder()
        .method(Method::GET)
        .uri(format!("{}/cargo_target-v1.tar.zst", handle.cache_url()))
        .body(Full::new(Bytes::new()))
        .unwrap();
    let get_res = client.request(get_req).await.unwrap();
    assert_eq!(get_res.status(), StatusCode::OK);
    let fetched = get_res.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(fetched, blob);

    // Missing cache key -> 404; unsafe cache keys -> 400; oversized (>16 MiB) -> 413.
    for bad_key in ["..", "evil..key", "bad$key"] {
        let bad_req = Request::builder()
            .method(Method::PUT)
            .uri(format!("{}/{bad_key}", handle.cache_url()))
            .body(Full::new(Bytes::from_static(b"x")))
            .unwrap();
        let bad_res = client.request(bad_req).await.unwrap();
        assert_eq!(bad_res.status(), StatusCode::BAD_REQUEST);
    }

    let miss_req = Request::builder()
        .method(Method::GET)
        .uri(format!("{}/missing-key", handle.cache_url()))
        .body(Full::new(Bytes::new()))
        .unwrap();
    assert_eq!(
        client.request(miss_req).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    let oversized = Bytes::from(vec![0xABu8; MAX_CACHE_BODY_BYTES + 1]);
    let big_req = Request::builder()
        .method(Method::PUT)
        .uri(format!("{}/too-large.bin", handle.cache_url()))
        .body(Full::new(oversized))
        .unwrap();
    let big_res = client.request(big_req).await.unwrap();
    assert_eq!(big_res.status(), StatusCode::PAYLOAD_TOO_LARGE);

    handle.shutdown().await;
}

// ---------------------------------------------------------------------------
// 4. Step-Snapshotting Job Executor, Mid-Job CoW Resume & SLSA v1.0 Tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn executes_job_scrubs_host_secrets_resumes_from_cow_snapshot_and_verifies_slsa_v1() {
    let temp = TempDir::new().expect("temp root");
    let workspace_dir = temp.path().join("workspace");
    let snapshot_root = temp.path().join("snapshots");
    let step0_counter_file = temp.path().join("step0_runs.log");
    fs::create_dir_all(&workspace_dir).unwrap();
    fs::write(workspace_dir.join("README.md"), b"initial repo state\n").unwrap();

    // Inject sensitive host environment variables to verify strict scrubbing in child shells.
    std::env::set_var("AWS_SECRET_ACCESS_KEY", "AKIA_HOST_LEAK_DO_NOT_PASS");
    std::env::set_var("GOOGLE_APPLICATION_CREDENTIALS", "/tmp/host-gcp-creds.json");
    std::env::set_var("GITHUB_TOKEN", "ghp_host_secret_token");
    std::env::set_var("KUBECONFIG", "/tmp/host-kubeconfig");

    let initial_yaml = format!(
        r#"
name: Build & Prove
env:
  APP_ENV: test-fork
jobs:
  verify:
    runs-on: ubuntu-latest
    steps:
      - id: prepare
        name: Prepare build artifact and check secret scrubbing
        run: |
          if [ -n "${{AWS_SECRET_ACCESS_KEY:-}}" ] || [ -n "${{GOOGLE_APPLICATION_CREDENTIALS:-}}" ] || [ -n "${{GITHUB_TOKEN:-}}" ] || [ -n "${{KUBECONFIG:-}}" ]; then
            echo "HOST SECRET LEAKED" >&2
            exit 99
          fi
          echo "run" >> "{counter}"
          printf "compiled-v1:${{{{ env.APP_ENV }}}}" > artifact.txt
      - id: flaky-step
        name: Broken migration step
        run: |
          echo "corrupted-partial-write" > dirty.tmp
          exit 1
      - id: package
        name: Package verified bundle
        run: |
          cat artifact.txt > final-package.txt
      - id: on-fail-hook
        name: Capture failure diagnostics
        if: failure()
        run: |
          echo "diagnostics-captured" > diag.txt
"#,
        counter = step0_counter_file.display()
    );

    let spec_v1 = parse_workflow_str(&initial_yaml).expect("parse workflow v1");
    let report_v1 = execute_workflow_job(
        &spec_v1,
        "verify",
        &workspace_dir,
        &snapshot_root,
        "1122334455667788",
        None,
        None,
    )
    .await
    .expect("execute v1");

    assert!(!report_v1.passed);
    assert_eq!(report_v1.resumed_from_step, None);
    assert!(report_v1.slsa_provenance_dsse.is_none());
    assert_eq!(report_v1.steps.len(), 4);
    assert_eq!(report_v1.steps[0].outcome, "success");
    assert_eq!(report_v1.steps[1].outcome, "failure");
    assert_eq!(report_v1.steps[1].exit_code, Some(1));
    assert_eq!(report_v1.steps[2].outcome, "skipped");
    assert_eq!(report_v1.steps[3].outcome, "success"); // `if: failure()` ran!

    // Step 0 snapshot exists and preserves clean pre-step-1 state (without `dirty.tmp`).
    assert!(snapshot_root.join("step-0/artifact.txt").is_file());
    assert!(!snapshot_root.join("step-0/dirty.tmp").exists());
    assert!(workspace_dir.join("dirty.tmp").exists());

    // Fix Step 1 and resume directly from step 1 (`resume_from_step = Some(1)`) with SLSA signing!
    let fixed_yaml = format!(
        r#"
name: Build & Prove
env:
  APP_ENV: test-fork
jobs:
  verify:
    runs-on: ubuntu-latest
    steps:
      - id: prepare
        name: Prepare build artifact and check secret scrubbing
        run: |
          echo "run" >> "{counter}"
          printf "compiled-v1:${{{{ env.APP_ENV }}}}" > artifact.txt
      - id: flaky-step
        name: Fixed migration step
        if: ${{{{ steps.prepare.outcome == 'success' }}}}
        run: |
          test ! -f dirty.tmp
          printf "+migrated" >> artifact.txt
      - id: package
        name: Package verified bundle
        run: |
          cp artifact.txt final-package.txt
      - id: on-fail-hook
        name: Capture failure diagnostics
        if: failure()
        run: |
          echo "should-not-run" > diag.txt
"#,
        counter = step0_counter_file.display()
    );

    let signer = ReceiptSigner::from_seed_bytes([0x77u8; 32]);
    let other_signer = ReceiptSigner::generate();
    let spec_v2 = parse_workflow_str(&fixed_yaml).expect("parse workflow v2");

    let report_v2 = execute_workflow_job(
        &spec_v2,
        "verify",
        &workspace_dir,
        &snapshot_root,
        "1122334455667788",
        Some(1),
        Some(&signer),
    )
    .await
    .expect("resume from step 1");

    assert!(report_v2.passed);
    assert_eq!(report_v2.resumed_from_step, Some(1));
    // Step 0 was NOT re-executed during resume!
    let step0_log = fs::read_to_string(&step0_counter_file).unwrap();
    assert_eq!(step0_log.lines().count(), 1);
    // Workspace was restored from `step-0` (so `dirty.tmp` and `diag.txt` from failed run were wiped).
    assert!(!workspace_dir.join("dirty.tmp").exists());
    assert!(!workspace_dir.join("diag.txt").exists());
    assert_eq!(
        fs::read_to_string(workspace_dir.join("final-package.txt")).unwrap(),
        "compiled-v1:test-fork+migrated"
    );

    assert_eq!(report_v2.steps.len(), 3);
    assert_eq!(report_v2.steps[0].step_index, 1);
    assert_eq!(report_v2.steps[0].outcome, "success");
    assert_eq!(report_v2.steps[1].step_index, 2);
    assert_eq!(report_v2.steps[1].outcome, "success");
    assert_eq!(report_v2.steps[2].step_index, 3);
    assert_eq!(report_v2.steps[2].outcome, "skipped");

    // Verify authentic SLSA Build Provenance v1.0 DSSE attestation & tamper rejection.
    let envelope = report_v2
        .slsa_provenance_dsse
        .as_ref()
        .expect("signed SLSA provenance envelope");
    assert_eq!(envelope.payload_type, "application/vnd.in-toto+json");

    let raw_statement = BASE64_STANDARD.decode(&envelope.payload_base64).unwrap();
    let statement: SlsaInTotoStatement = serde_json::from_slice(&raw_statement).unwrap();
    assert_eq!(statement.statement_type, "https://in-toto.io/Statement/v1");
    assert_eq!(statement.predicate_type, SLSA_PROVENANCE_V1_TYPE);
    assert_eq!(
        statement.predicate.build_definition.external_parameters["commit_sha"],
        json!("1122334455667788")
    );
    assert_eq!(
        statement.predicate.build_definition.external_parameters["resumed_from_step"],
        json!(1)
    );

    assert!(verify_slsa_provenance(envelope, &signer.public_key_hex()).unwrap());
    assert!(!verify_slsa_provenance(envelope, &other_signer.public_key_hex()).unwrap());

    // Tampered payload -> Ok(false).
    let mut tampered_payload = envelope.clone();
    let mut modified_stmt = statement.clone();
    modified_stmt.subject[0].name = "tampered/job".to_string();
    tampered_payload.payload_base64 =
        BASE64_STANDARD.encode(serde_json::to_vec(&modified_stmt).unwrap());
    assert!(!verify_slsa_provenance(&tampered_payload, &signer.public_key_hex()).unwrap());

    // Tampered signature -> Ok(false).
    let mut tampered_sig = envelope.clone();
    tampered_sig.signatures[0].sig_base64 = BASE64_STANDARD.encode([0u8; 64]);
    assert!(!verify_slsa_provenance(&tampered_sig, &signer.public_key_hex()).unwrap());

    // Malformed hex / base64 -> Err.
    assert!(verify_slsa_provenance(envelope, "not-hex!!").is_err());
    let mut bad_b64 = envelope.clone();
    bad_b64.payload_base64 = "***invalid***".to_string();
    assert!(verify_slsa_provenance(&bad_b64, &signer.public_key_hex()).is_err());

    // ProtocolError conversion check.
    let proto_err: ProtocolError = RunnerError::UnknownJob("missing".to_string()).into();
    assert!(matches!(proto_err, ProtocolError::Operation(_)));
}

#[tokio::test]
async fn uses_step_fails_job_with_unsupported_outcome() {
    let temp = TempDir::new().expect("temp root");
    let workspace_dir = temp.path().join("workspace");
    let snapshot_root = temp.path().join("snapshots");
    fs::create_dir_all(&workspace_dir).unwrap();

    let yaml = r#"
name: Unsupported Action Check
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - id: checkout
        name: Checkout repository
        uses: actions/checkout@v4
      - id: build
        name: Should be skipped after unsupported uses step
        run: echo "should-not-run" > ran.txt
      - id: failure-hook
        name: Inspect unsupported step outcome on failure
        if: failure() && steps.checkout.outcome == 'unsupported'
        run: echo "captured-unsupported" > failure_hook.txt
"#;

    let spec = parse_workflow_str(yaml).expect("parse workflow with uses step");
    let signer = ReceiptSigner::from_seed_bytes([0x31u8; 32]);
    let report = execute_workflow_job(
        &spec,
        "build",
        &workspace_dir,
        &snapshot_root,
        "abcdef0123456789",
        None,
        Some(&signer),
    )
    .await
    .expect("execute job with uses step");

    assert!(!report.passed, "uses: step must fail the job");
    assert!(
        report.slsa_provenance_dsse.is_none(),
        "failed/unsupported workflow run must not mint signed SLSA provenance"
    );
    assert_eq!(report.steps.len(), 3);

    assert_eq!(report.steps[0].id.as_deref(), Some("checkout"));
    assert_eq!(report.steps[0].outcome, "unsupported");
    assert_eq!(report.steps[0].exit_code, None);
    assert_eq!(report.steps[0].snapshot_dir, None);

    assert_eq!(report.steps[1].id.as_deref(), Some("build"));
    assert_eq!(report.steps[1].outcome, "skipped");
    assert_eq!(report.steps[1].exit_code, None);
    assert!(!workspace_dir.join("ran.txt").exists());

    assert_eq!(report.steps[2].id.as_deref(), Some("failure-hook"));
    assert_eq!(report.steps[2].outcome, "success");
    assert_eq!(
        fs::read_to_string(workspace_dir.join("failure_hook.txt")).unwrap(),
        "captured-unsupported\n"
    );
}

#[tokio::test]
async fn uses_step_cannot_be_masked_by_continue_on_error_while_skipped_uses_stays_skipped() {
    let temp = TempDir::new().expect("temp root");
    let signer = ReceiptSigner::from_seed_bytes([0x32u8; 32]);

    // 1. `continue-on-error: true` on a non-skipped `uses:` step still fails as `unsupported`.
    let ws_masked = temp.path().join("ws-masked");
    let snaps_masked = temp.path().join("snaps-masked");
    fs::create_dir_all(&ws_masked).unwrap();

    let masked_yaml = r#"
name: Continue On Error Uses
env:
  NODE_ACTION_TAG: v4
jobs:
  check:
    runs-on: ubuntu-latest
    steps:
      - id: skipped-uses
        if: false
        uses: actions/cache@v4
      - id: active-uses
        continue-on-error: true
        uses: actions/setup-node@${{ env.NODE_ACTION_TAG }}
      - id: post-step
        run: echo "should-not-run" > post.txt
"#;
    let masked_spec = parse_workflow_str(masked_yaml).expect("parse masked_yaml");
    let masked_report = execute_workflow_job(
        &masked_spec,
        "check",
        &ws_masked,
        &snaps_masked,
        "1234567890abcdef",
        None,
        Some(&signer),
    )
    .await
    .expect("execute masked_spec");

    assert!(!masked_report.passed);
    assert!(masked_report.slsa_provenance_dsse.is_none());
    assert_eq!(masked_report.steps.len(), 3);
    assert_eq!(masked_report.steps[0].outcome, "skipped");
    assert_eq!(masked_report.steps[0].exit_code, None);
    assert_eq!(masked_report.steps[1].outcome, "unsupported");
    assert_eq!(masked_report.steps[1].exit_code, None);
    assert_eq!(masked_report.steps[2].outcome, "skipped");
    assert!(!ws_masked.join("post.txt").exists());

    // 2. A skipped (`if: false`) `uses:` step stays `skipped` and allows subsequent `run:` steps to pass.
    let ws_skipped = temp.path().join("ws-skipped");
    let snaps_skipped = temp.path().join("snaps-skipped");
    fs::create_dir_all(&ws_skipped).unwrap();

    let skipped_only_yaml = r#"
name: Skipped Uses Only
jobs:
  check:
    runs-on: ubuntu-latest
    steps:
      - id: conditional-uses
        if: ${{ false }}
        uses: actions/checkout@v4
      - id: real-run
        run: printf "ok" > result.txt
"#;
    let skipped_spec = parse_workflow_str(skipped_only_yaml).expect("parse skipped_only_yaml");
    let skipped_report = execute_workflow_job(
        &skipped_spec,
        "check",
        &ws_skipped,
        &snaps_skipped,
        "1234567890abcdef",
        None,
        Some(&signer),
    )
    .await
    .expect("execute skipped_spec");

    assert!(skipped_report.passed);
    assert!(skipped_report.slsa_provenance_dsse.is_some());
    assert_eq!(skipped_report.steps.len(), 2);
    assert_eq!(skipped_report.steps[0].outcome, "skipped");
    assert_eq!(skipped_report.steps[0].exit_code, None);
    assert_eq!(skipped_report.steps[1].outcome, "success");
    assert_eq!(skipped_report.steps[1].exit_code, Some(0));
    assert_eq!(
        fs::read_to_string(ws_skipped.join("result.txt")).unwrap(),
        "ok"
    );

    // 3. Malformed expression inside `uses:` propagates `RunnerError::ExpressionSyntax`.
    let ws_bad_expr = temp.path().join("ws-bad-expr");
    let snaps_bad_expr = temp.path().join("snaps-bad-expr");
    let bad_expr_spec = parse_workflow_str(
        "name: BadExpr\njobs:\n  j:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@${{ unclosed\n",
    )
    .expect("parse workflow with unclosed template in uses");
    let err = execute_workflow_job(
        &bad_expr_spec,
        "j",
        &ws_bad_expr,
        &snaps_bad_expr,
        "1234567890abcdef",
        None,
        None,
    )
    .await
    .expect_err("unclosed expression in uses: must return error");
    assert!(matches!(err, RunnerError::ExpressionSyntax(_)));
}
