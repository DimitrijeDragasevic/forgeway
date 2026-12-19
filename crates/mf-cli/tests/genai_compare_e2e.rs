//! Real end-to-end test for `MakefastEngine::compare_branch_async` with live OTLP `gen_ai.*`
//! span emission from baseline & candidate forked HTTP services, `[genai]` budget gating,
//! Markdown reporting, and signed Ed25519 DSSE receipt verification.

use std::fs;
use std::process::Command;

use mf_cli::MakefastEngine;
use mf_protocol::CompareBranchRequest;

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
async fn compare_branch_captures_live_otlp_genai_spans_and_enforces_budgets() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path();

    git(repo, &["init", "-b", "main"]);
    git(repo, &["config", "user.email", "test@makefast.dev"]);
    git(repo, &["config", "user.name", "Makefast Test"]);

    fs::write(
        repo.join("makefast.toml"),
        r#"[project]
name = "agent-service"
default_branch = "main"

[approval]
mode = "ask"

[genai]
max_cost_regression_pct = 20.0
max_token_regression_pct = 25.0
max_guardrail_rate = 0.05
min_handoff_success_rate = 0.95
"#,
    )
    .expect("write makefast.toml");

    // Baseline Python HTTP service: emits clean OTLP `gen_ai.*` spans to OTEL_EXPORTER_OTLP_ENDPOINT.
    let base_server = r#"import http.server, json, os, sys, time, urllib.request

PORT = int(os.environ.get("PORT", "8080"))
OTLP = os.environ.get("OTEL_EXPORTER_OTLP_ENDPOINT", "").rstrip("/")

def emit_genai(trace_id):
    if not OTLP or not trace_id:
        return
    now_ns = int(time.time() * 1_000_000_000)
    payload = {
        "resourceSpans": [{
            "resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "agent-service"}}]},
            "scopeSpans": [{
                "spans": [
                    {
                        "traceId": trace_id,
                        "spanId": "1111111111111111",
                        "name": "invoke_agent planner",
                        "kind": 1,
                        "startTimeUnixNano": str(now_ns),
                        "endTimeUnixNano": str(now_ns + 40_000_000),
                        "attributes": [
                            {"key": "gen_ai.operation.name", "value": {"stringValue": "invoke_agent"}},
                            {"key": "gen_ai.agent.name", "value": {"stringValue": "planner"}}
                        ]
                    },
                    {
                        "traceId": trace_id,
                        "spanId": "2222222222222222",
                        "parentSpanId": "1111111111111111",
                        "name": "chat gpt-4o-mini",
                        "kind": 3,
                        "startTimeUnixNano": str(now_ns + 5_000_000),
                        "endTimeUnixNano": str(now_ns + 25_000_000),
                        "attributes": [
                            {"key": "gen_ai.operation.name", "value": {"stringValue": "chat"}},
                            {"key": "gen_ai.provider.name", "value": {"stringValue": "openai"}},
                            {"key": "gen_ai.request.model", "value": {"stringValue": "gpt-4o-mini"}},
                            {"key": "gen_ai.usage.input_tokens", "value": {"intValue": 500}},
                            {"key": "gen_ai.usage.output_tokens", "value": {"intValue": 100}}
                        ]
                    },
                    {
                        "traceId": trace_id,
                        "spanId": "3333333333333333",
                        "parentSpanId": "1111111111111111",
                        "name": "invoke_agent worker",
                        "kind": 1,
                        "startTimeUnixNano": str(now_ns + 26_000_000),
                        "endTimeUnixNano": str(now_ns + 38_000_000),
                        "attributes": [
                            {"key": "gen_ai.operation.name", "value": {"stringValue": "invoke_agent"}},
                            {"key": "gen_ai.agent.name", "value": {"stringValue": "worker"}}
                        ]
                    }
                ]
            }]
        }]
    }
    req = urllib.request.Request(
        OTLP + "/v1/traces",
        data=json.dumps(payload).encode(),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    try:
        urllib.request.urlopen(req, timeout=1.0).read()
    except Exception:
        pass

class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        tp = self.headers.get("traceparent", "")
        parts = tp.split("-")
        tid = parts[1] if len(parts) >= 3 else ""
        if self.path == "/api/agent":
            emit_genai(tid)
            body = json.dumps({"ok": True, "mode": "base"}).encode()
        else:
            body = json.dumps({"status": "ok"}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *args): pass

http.server.ThreadingHTTPServer(("127.0.0.1", PORT), H).serve_forever()
"#;
    fs::write(repo.join("server.py"), base_server).expect("write base server.py");
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "initial agent service"]);

    // Candidate branch: regresses token usage + model cost + triggers guardrail + fails handoff!
    git(repo, &["checkout", "-b", "feat/agent-regression"]);
    let cand_server = base_server
        .replace("gpt-4o-mini", "gpt-4o")
        .replace(r#""intValue": 500"#, r#""intValue": 2500"#)
        .replace(r#""intValue": 100"#, r#""intValue": 500"#)
        .replace(
            r#"{"key": "gen_ai.agent.name", "value": {"stringValue": "worker"}}"#,
            r#"{"key": "gen_ai.agent.name", "value": {"stringValue": "worker"}}, {"key": "guardrail.triggered", "value": {"boolValue": True}}"#,
        )
        .replace(
            r#""name": "invoke_agent worker","#,
            r#""name": "invoke_agent worker", "status": {"code": 2, "message": "handoff failed"},"#,
        );
    fs::write(repo.join("server.py"), cand_server).expect("write cand server.py");
    git(repo, &["add", "server.py"]);
    git(repo, &["commit", "-m", "regress agent prompt and handoff"]);

    let engine = MakefastEngine::open_or_default(repo).expect("open engine");
    let resp = engine
        .compare_branch_async(&CompareBranchRequest {
            app_name: Some("agent-service".to_string()),
            feature_name: Some("feat/agent-regression".to_string()),
            baseline_ref: Some("main".to_string()),
            candidate_ref: Some("HEAD".to_string()),
            rounds: Some(3),
            warmup_rounds: Some(1),
            concurrency: Some(1),
            start_cmd: Some("python3 server.py".to_string()),
            health_path: Some("/health".to_string()),
            extra_endpoints: vec!["GET /api/agent".to_string()],
            ..Default::default()
        })
        .await
        .expect("compare_branch_async");

    let genai = resp
        .profile
        .genai
        .as_ref()
        .expect("profile.genai must be populated from live OTLP spans");
    assert!(
        genai.cost_delta_pct > 20.0,
        "expected cost_delta_pct > 20.0, got genai={genai:#?}"
    );
    assert!(genai.tokens_delta_pct > 25.0);
    assert_eq!(genai.base.handoff_success_rate, 1.0);
    assert_eq!(genai.candidate.handoff_success_rate, 0.0);
    assert!(genai.candidate.guardrail_rate > 0.05);

    assert!(!resp.passed, "budget violation must block PR");
    assert_eq!(resp.verdict, "blocked_regression");
    assert!(resp.receipt_verified);
    assert!(resp.markdown_report.contains("### AI"));
    assert!(resp
        .failure_reasons
        .iter()
        .any(|r| r.contains("LLM cost/req")));
    assert!(resp
        .failure_reasons
        .iter()
        .any(|r| r.contains("Handoff success")));
}
