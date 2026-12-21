//! End-to-end production tests for:
//! 1. Native Google Gemini provider wire format & tool calling (`ModelProvider::Gemini`).
//! 2. Local BYOK AI config persistence (`.makefast/ai-config.json`, 0600) -> `run_auto_measure_pipeline`
//!    -> real OS sandbox execution of AI-authored passing & failing Python tests -> full capture of
//!    `source_code`, `rationale`, `measures`, `exit_code`, `failure_output` -> PR failure report in
//!    `profile.delta.failure_reasons` + zero secret leakage into the sandbox.

use std::convert::Infallible;
use std::fs;
use std::net::SocketAddr;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::header::CONTENT_TYPE;
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_agent::{
    run_auto_measure_pipeline, AgentToolSpec, AutoMeasureContext, ChatTurnMessage, ChatTurnRequest,
    ModelGateway, ModelProvider,
};
use mf_forge_mcp::StateStore;
use mf_gate::ReceiptSigner;
use mf_protocol::{AutoMeasureRequest, MakefastConfig};
use mf_telemetry::TelemetryStore;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;

fn git(dir: &std::path::Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn gemini_provider_sends_x_goog_api_key_and_parses_tool_calls() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let captured_path: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let captured_key: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let captured_body: Arc<Mutex<Value>> = Arc::new(Mutex::new(Value::Null));

    let p_clone = Arc::clone(&captured_path);
    let k_clone = Arc::clone(&captured_key);
    let b_clone = Arc::clone(&captured_body);
    let srv = tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            let io = TokioIo::new(stream);
            let svc = service_fn(move |req: Request<Incoming>| {
                let p_clone = Arc::clone(&p_clone);
                let k_clone = Arc::clone(&k_clone);
                let b_clone = Arc::clone(&b_clone);
                async move {
                    *p_clone.lock().unwrap() = req.uri().path().to_string();
                    *k_clone.lock().unwrap() = req
                        .headers()
                        .get("x-goog-api-key")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    let body = req.into_body().collect().await.unwrap().to_bytes();
                    *b_clone.lock().unwrap() = serde_json::from_slice(&body).unwrap_or(Value::Null);

                    let reply = json!({
                        "candidates": [{
                            "content": {
                                "role": "model",
                                "parts": [
                                    { "text": "Checking changed file" },
                                    {
                                        "functionCall": {
                                            "name": "read_file",
                                            "args": { "path": "pricing.py" }
                                        }
                                    }
                                ]
                            },
                            "finishReason": "STOP"
                        }],
                        "usageMetadata": {
                            "promptTokenCount": 120,
                            "candidatesTokenCount": 42
                        }
                    });
                    Ok::<_, Infallible>(
                        Response::builder()
                            .status(StatusCode::OK)
                            .header(CONTENT_TYPE, "application/json")
                            .body(Full::new(Bytes::from(serde_json::to_vec(&reply).unwrap())))
                            .unwrap(),
                    )
                }
            });
            let _ = http1::Builder::new().serve_connection(io, svc).await;
        }
    });

    let gateway = ModelGateway::new(format!("http://{addr}"), "AIza-test-gemini-secret-1234")
        .expect("create gemini gateway");
    let turn_req = ChatTurnRequest {
        provider: ModelProvider::Gemini,
        model: "gemini-2.5-flash".to_string(),
        trusted_system: "You are a test engineer.".to_string(),
        quarantined_inputs: Vec::new(),
        messages: vec![ChatTurnMessage::User("Inspect pricing.py".to_string())],
        tools: vec![AgentToolSpec {
            name: "read_file".to_string(),
            description: "Read a file".to_string(),
            parameters_schema: json!({
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"]
            }),
        }],
        max_tokens: 512,
    };

    let resp = gateway.chat_turn_with_tools(&turn_req).await.unwrap();
    srv.abort();

    assert_eq!(
        captured_path.lock().unwrap().as_str(),
        "/v1beta/models/gemini-2.5-flash:generateContent"
    );
    assert_eq!(
        captured_key.lock().unwrap().as_str(),
        "AIza-test-gemini-secret-1234"
    );
    assert!(captured_body
        .lock()
        .unwrap()
        .get("systemInstruction")
        .is_some());
    let calls = resp.tool_calls().expect("expected Gemini tool calls");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].tool_name, "read_file");
    assert_eq!(calls[0].arguments["path"], "pricing.py");
    assert_eq!(resp.input_tokens, 120);
    assert_eq!(resp.output_tokens, 42);
}

#[tokio::test]
async fn auto_measure_runs_saved_key_ai_tests_in_real_sandbox_and_reports_pr_failure() {
    // 1. Create a real temporary git repo with a clean baseline and a buggy candidate commit
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path();
    git(repo, &["init", "-b", "main"]);
    git(repo, &["config", "user.name", "Makefast Test"]);
    git(repo, &["config", "user.email", "test@makefast.local"]);

    fs::write(
        repo.join("makefast.toml"),
        "[project]\nname = \"discount-demo\"\ndefault_branch = \"main\"\n",
    )
    .unwrap();
    fs::write(
        repo.join("discount.py"),
        "def apply_discount(total, off):\n    return max(0, total - off)\n",
    )
    .unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "baseline: clamped discount"]);

    // Candidate branch introduces a bug: drops the clamp so total can go negative
    fs::write(
        repo.join("discount.py"),
        "def apply_discount(total, off):\n    return total - off\n",
    )
    .unwrap();
    git(repo, &["add", "discount.py"]);
    git(repo, &["commit", "-m", "candidate: remove clamp"]);

    // 2. Spawn a local OpenAI-compatible LLM server that authors 2 real Python tests:
    //    - test_valid_discount.py (passes on both base and candidate, and verifies API key is NOT in env)
    //    - test_negative_clamp.py (passes on baseline, FAILS on candidate with AssertionError)
    let turn_counter = Arc::new(AtomicUsize::new(0));
    let seen_auth = Arc::new(Mutex::new(String::new()));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let llm_addr = listener.local_addr().unwrap();

    let turns_clone = Arc::clone(&turn_counter);
    let auth_clone = Arc::clone(&seen_auth);
    let llm_srv = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let turns = Arc::clone(&turns_clone);
            let auth_seen = Arc::clone(&auth_clone);
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let svc = service_fn(move |req: Request<Incoming>| {
                    let turns = Arc::clone(&turns);
                    let auth_seen = Arc::clone(&auth_seen);
                    async move {
                        if let Some(auth) = req
                            .headers()
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                        {
                            *auth_seen.lock().unwrap() = auth.to_string();
                        }
                        let _ = req.into_body().collect().await;
                        let turn = turns.fetch_add(1, Ordering::SeqCst);

                        let payload = if turn == 0 {
                            let passing_code = concat!(
                                "import os\n",
                                "from discount import apply_discount\n",
                                "assert 'OPENAI_API_KEY' not in os.environ\n",
                                "assert 'MAKEFAST_LLM_API_KEY' not in os.environ\n",
                                "assert apply_discount(100, 25) == 75\n",
                            );
                            let failing_code = concat!(
                                "from discount import apply_discount\n",
                                "got = apply_discount(100, 150)\n",
                                "assert got == 0, f'negative total leaked: {got}'\n",
                            );
                            json!({
                                "id": "chatcmpl_1",
                                "choices": [{
                                    "index": 0,
                                    "message": {
                                        "role": "assistant",
                                        "content": "Authoring boundary tests for discount.py",
                                        "tool_calls": [
                                            {
                                                "id": "call_w1",
                                                "type": "function",
                                                "function": {
                                                    "name": "write_benchmark_test",
                                                    "arguments": serde_json::to_string(&json!({
                                                        "path": "tests/test_valid_discount.py",
                                                        "content": passing_code
                                                    })).unwrap()
                                                }
                                            },
                                            {
                                                "id": "call_w2",
                                                "type": "function",
                                                "function": {
                                                    "name": "write_benchmark_test",
                                                    "arguments": serde_json::to_string(&json!({
                                                        "path": "tests/test_negative_clamp.py",
                                                        "content": failing_code
                                                    })).unwrap()
                                                }
                                            }
                                        ]
                                    },
                                    "finish_reason": "tool_calls"
                                }],
                                "usage": { "prompt_tokens": 100, "completion_tokens": 80 }
                            })
                        } else {
                            json!({
                                "id": "chatcmpl_2",
                                "choices": [{
                                    "index": 0,
                                    "message": {
                                        "role": "assistant",
                                        "content": "Submitting measurement plan",
                                        "tool_calls": [{
                                            "id": "call_submit",
                                            "type": "function",
                                            "function": {
                                                "name": "submit_measurement_plan",
                                                "arguments": serde_json::to_string(&json!({
                                                    "rationale": "Verify discount math and clamp invariant on modified discount.py",
                                                    "test_commands": [
                                                        {
                                                            "name": "test_valid_discount",
                                                            "language": "python",
                                                            "source_file": "tests/test_valid_discount.py",
                                                            "command": ["python3", "tests/test_valid_discount.py"],
                                                            "rationale": "Confirm normal discounts still subtract accurately and secrets are absent.",
                                                            "measures": "Standard discount correctness and execution latency."
                                                        },
                                                        {
                                                            "name": "test_negative_clamp",
                                                            "language": "python",
                                                            "source_file": "tests/test_negative_clamp.py",
                                                            "command": ["python3", "tests/test_negative_clamp.py"],
                                                            "rationale": "Catch negative order total when discount exceeds subtotal.",
                                                            "measures": "Zero-floor invariant on over-discounted orders and runtime delta."
                                                        }
                                                    ],
                                                    "http_requests": []
                                                })).unwrap()
                                            }
                                        }]
                                    },
                                    "finish_reason": "tool_calls"
                                }],
                                "usage": { "prompt_tokens": 150, "completion_tokens": 90 }
                            })
                        };

                        Ok::<_, Infallible>(
                            Response::builder()
                                .status(StatusCode::OK)
                                .header(CONTENT_TYPE, "application/json")
                                .body(Full::new(Bytes::from(
                                    serde_json::to_vec(&payload).unwrap(),
                                )))
                                .unwrap(),
                        )
                    }
                });
                let _ = http1::Builder::new().serve_connection(io, svc).await;
            });
        }
    });

    // 3. Execute `run_auto_measure_pipeline` with headless CI request-level LLM endpoint + key
    let state_dir = repo.join(".makefast");
    let state_store = StateStore::open(state_dir.join("state.db")).unwrap();
    let telemetry_store = Arc::new(TelemetryStore::open(state_dir.join("telemetry.db")).unwrap());
    let signer = ReceiptSigner::from_seed_bytes([7u8; 32]);
    let cfg = MakefastConfig::named("discount-demo");

    let ctx = AutoMeasureContext {
        root_dir: repo,
        state_dir: &state_dir,
        config: &cfg,
        signer: &signer,
        state_store: &state_store,
        telemetry_store: &telemetry_store,
        alarm_engine: None,
    };

    let req = AutoMeasureRequest {
        baseline_ref: Some("HEAD~1".to_string()),
        candidate_ref: Some("HEAD".to_string()),
        rounds: Some(1),
        warmup_rounds: Some(0),
        concurrency: Some(1),
        llm_provider: Some("openai_compatible".to_string()),
        llm_model: Some("gpt-4o".to_string()),
        llm_endpoint: Some(format!("http://{llm_addr}")),
        llm_api_key: Some("sk-live-secret-key-9999".to_string()),
        max_agent_turns: Some(4),
        ..Default::default()
    };

    let resp = run_auto_measure_pipeline(&ctx, &req).await.unwrap();
    llm_srv.abort();

    // Verify saved API key was used for LLM call
    assert_eq!(
        seen_auth.lock().unwrap().as_str(),
        "Bearer sk-live-secret-key-9999"
    );

    // Verify both AI-authored tests were captured with source_code, rationale, measures, and real results
    let targets = &resp.discovery.measured_test_targets;
    let valid_t = targets
        .iter()
        .find(|t| t.name == "test_valid_discount")
        .expect("test_valid_discount recorded");
    assert_eq!(valid_t.origin, "agent_generated");
    assert!(
        valid_t.passed,
        "valid discount test must pass in real sandbox (exit={:?}, out={:?})",
        valid_t.exit_code, valid_t.failure_output
    );
    assert_eq!(valid_t.exit_code, Some(0));
    assert_eq!(
        valid_t.rationale.as_deref(),
        Some("Confirm normal discounts still subtract accurately and secrets are absent.")
    );
    assert_eq!(
        valid_t.measures.as_deref(),
        Some("Standard discount correctness and execution latency.")
    );
    assert!(valid_t
        .source_code
        .as_deref()
        .unwrap_or("")
        .contains("apply_discount(100, 25) == 75"));

    let fail_t = targets
        .iter()
        .find(|t| t.name == "test_negative_clamp")
        .expect("test_negative_clamp recorded");
    assert_eq!(fail_t.origin, "agent_generated");
    assert!(!fail_t.passed, "buggy candidate must fail clamp test");
    assert_eq!(fail_t.exit_code, Some(1));
    assert_eq!(
        fail_t.rationale.as_deref(),
        Some("Catch negative order total when discount exceeds subtotal.")
    );
    assert_eq!(
        fail_t.measures.as_deref(),
        Some("Zero-floor invariant on over-discounted orders and runtime delta.")
    );
    assert!(fail_t
        .source_code
        .as_deref()
        .unwrap_or("")
        .contains("apply_discount(100, 150)"));
    let fail_out = fail_t.failure_output.as_deref().unwrap_or("");
    assert!(
        fail_out.contains("negative total leaked: -50"),
        "failure output must capture real AssertionError: {fail_out}"
    );
    assert!(
        !fail_out.contains("sk-live-secret-key-9999"),
        "API key must never leak into test output"
    );

    // Verify PR failure report on profile.delta
    assert_eq!(resp.profile.delta.verdict, "blocked_regression");
    assert!(
        resp.profile.delta.failure_reasons.iter().any(|r| {
            r.contains("test_negative_clamp")
                && r.contains("Catch negative order total when discount exceeds subtotal.")
                && r.contains("Zero-floor invariant on over-discounted orders")
                && r.contains("negative total leaked: -50")
        }),
        "PR failure reasons must explain why AI test failed: {:?}",
        resp.profile.delta.failure_reasons
    );

    // Verify SQLite persistence round-trip preserves full AI test metadata & failure reasons
    let stored = telemetry_store.list_feature_profiles(5).unwrap();
    let persisted = stored
        .iter()
        .find(|p| p.profile_id == resp.profile.profile_id)
        .expect("profile persisted in SQLite");
    assert_eq!(persisted.delta.verdict, "blocked_regression");
    assert!(!persisted.delta.failure_reasons.is_empty());
    let persisted_fail = persisted
        .discovery
        .as_ref()
        .unwrap()
        .measured_test_targets
        .iter()
        .find(|t| t.name == "test_negative_clamp")
        .unwrap();
    assert!(persisted_fail
        .source_code
        .as_deref()
        .unwrap_or("")
        .contains("apply_discount"));
    assert!(persisted_fail
        .failure_output
        .as_deref()
        .unwrap_or("")
        .contains("-50"));
}
