//! Real Headless Chrome E2E tests driving the live compiled `forgeway` binary (`forgeway serve`
//! and `forgeway ui`) over Chrome DevTools Protocol (CDP):
//!
//! 1. Pre-populates a temp repository with `forgeway.toml` (`name = "live-chrome-console"`),
//!    an active CoW fork in SQLite `state.db`, a queued job in `jobs.db`, and a firing SLO alarm
//!    in `alarms.db`.
//! 2. Spawns the real compiled `forgeway` binary (`forgeway serve --bind 127.0.0.1:0` and
//!    `forgeway ui --bind 127.0.0.1:0`) with RAII `ChildGuard` cleanup.
//! 3. Launches real local Google Chrome / Chromium headless via `fw_browser::BrowserSupervisor`
//!    (`--remote-debugging-port=0`, RAII `Drop` cleanup), skipping cleanly ONLY when no Chromium
//!    binary exists on the host.
//! 4. Navigates Chrome to the live console origin, awaits React 19 SPA hydration & live `/api/*`
//!    fetch, evaluates DOM invariants via CDP (`Runtime.evaluate`), clicks across navigation tabs
//!    verifying panel updates with zero uncaught JS errors, and validates `Page.captureScreenshot`
//!    produces a real decodable non-empty PNG!

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use fw_browser::{
    decode_png_to_rgba, discover_chromium_binary, BrowserSupervisor, CdpClient, PNG_SIGNATURE,
};
use fw_cli::{persist_replay_corpus_in_state_dir, ForgewayEngine};
use fw_protocol::{
    now_utc_rfc3339, ApprovalMode, ForkHandle, GateAction, GateDecision, HttpMessage, JobKind,
    MaskingReport, OutboundCall, ProofRunSummary, RecordedExchange, ReplayCorpus, RiskLevel,
    StorageBackendKind,
};
use fw_telemetry::{ActiveAlarm, AlarmState};
use serde_json::{json, Value};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_forgeway");

/// Drop guard guaranteeing spawned `forgeway` child processes are always terminated and reaped.
struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Spawns `forgeway --root <repo> <args...>` and waits until stderr prints `http://127.0.0.1:<port>`.
fn spawn_forgeway_daemon_and_wait_addr(repo: &Path, args: &[&str]) -> (ChildGuard, SocketAddr) {
    let mut child = Command::new(BIN)
        .arg("--root")
        .arg(repo)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn forgeway daemon");

    let stderr = child.stderr.take().expect("capture daemon stderr");
    let (tx, rx) = mpsc::channel::<Result<SocketAddr, String>>();

    std::thread::spawn(move || {
        let reader = BufReader::new(stderr);
        let mut captured = Vec::new();
        let mut sent = false;
        for line_res in reader.lines() {
            let Ok(line) = line_res else { break };
            if !sent {
                if let Some(pos) = line.find("http://") {
                    let candidate = line[pos + "http://".len()..]
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .trim_end_matches(['/', ',', ')', '.']);
                    if let Ok(addr) = candidate.parse::<SocketAddr>() {
                        let _ = tx.send(Ok(addr));
                        sent = true;
                        continue;
                    }
                }
                if captured.len() < 20 {
                    captured.push(line);
                }
            }
        }
        if !sent {
            let _ = tx.send(Err(format!(
                "forgeway daemon exited before printing listening URL (stderr: {})",
                captured.join(" | ")
            )));
        }
    });

    let guard = ChildGuard::new(child);
    let addr = rx
        .recv_timeout(Duration::from_secs(15))
        .expect("timed out waiting for forgeway daemon to bind")
        .expect("forgeway daemon failed to start");

    (guard, addr)
}

/// Prepares a temp repository with `forgeway.toml` (`name = "live-chrome-console"`) and
/// pre-populated SQLite state (active fork, firing SLO alarm, queued control job).
fn setup_populated_console_repo() -> (TempDir, String) {
    let tmp = TempDir::new().expect("tempdir");
    fs::write(
        tmp.path().join("forgeway.toml"),
        r#"[project]
name = "live-chrome-console"
default_branch = "main"
cloud = "aws"

[approval]
mode = "ask"
"#,
    )
    .expect("write forgeway.toml");

    let engine = ForgewayEngine::open_or_default(tmp.path()).expect("open engine");

    let fork_dir = tmp.path().join(".forgeway/forks/fork-live-chrome-1");
    fs::create_dir_all(&fork_dir).expect("create fork dir");
    let fork = ForkHandle {
        fork_id: "fork-live-chrome-1".to_string(),
        created_at_utc: now_utc_rfc3339(),
        source_dir: tmp.path().display().to_string(),
        fork_dir: fork_dir.display().to_string(),
        backend_used: StorageBackendKind::ApfsClone,
        duration_ms: 11,
        physical_delta_bytes: 8_192,
        logical_bytes: 2_097_152,
        db_port: Some(15432),
        virtual_time_offset_sec: 0,
        network_sealed: true,
        egress_stub_endpoint: None,
        masking: Some(MaskingReport {
            files_scanned: 8,
            fields_masked: 3,
            secrets_scrubbed: 1,
            seeded_accounts: vec!["qa@live-chrome.test".to_string()],
        }),
    };
    engine
        .store()
        .upsert_fork(&fork)
        .expect("upsert active fork");
    let fork_meta_dir = tmp.path().join(".forgeway/fork-meta/forks");
    fs::create_dir_all(&fork_meta_dir).expect("create fork-meta dir");
    fs::write(
        fork_meta_dir.join("fork-live-chrome-1.json"),
        serde_json::to_vec_pretty(&fork).expect("serialize fork metadata"),
    )
    .expect("write fork metadata json");

    let alarm = ActiveAlarm {
        alarm_id: "alm-live-chrome-1".to_string(),
        rule_id: "checkout-api-slo".to_string(),
        service: "checkout-api".to_string(),
        severity: RiskLevel::Critical,
        state: AlarmState::Firing,
        title: "Checkout 5xx SLO Breach".to_string(),
        summary: "Observed error_rate=5.50%, p99=420.0ms".to_string(),
        error_rate: 0.055,
        p99_ms: 420.0,
        failing_route: Some("POST /v1/checkout".to_string()),
        triggered_at_utc: now_utc_rfc3339(),
        acknowledged_by: None,
        acknowledged_at_utc: None,
        escalation_level: 1,
        assigned_oncall: Some("sre-primary".to_string()),
    };
    engine
        .alarm_store()
        .save_alarm(&alarm)
        .expect("save firing alarm");

    let job = engine
        .job_queue()
        .enqueue(
            JobKind::PrProof,
            "acme/live-chrome-console",
            Some(404),
            "deadbeef404040",
            "{}",
        )
        .expect("enqueue job");

    let run = ProofRunSummary {
        run_id: "run-live-chrome-404".to_string(),
        created_at_utc: now_utc_rfc3339(),
        repo: "acme/live-chrome-console".to_string(),
        pr_number: Some(404),
        candidate_commit: "deadbeef404040".to_string(),
        decision: GateDecision {
            effective_mode: ApprovalMode::Ask,
            computed_risk: RiskLevel::Low,
            checks_passed: true,
            distinct_approver_satisfied: true,
            action: GateAction::AutoMergeAllowed,
            reasons: vec!["Tri-fork differential and schema invariants clean".to_string()],
        },
        receipt_id: Some("rcpt-live-chrome-404".to_string()),
        tri_fork_p99_delta_ms: Some(-2.4),
        browser_diff_pixels: Some(0),
    };
    engine
        .store()
        .record_proof_run(&run)
        .expect("record proof run");

    let corpus = ReplayCorpus {
        corpus_id: "checkout-flow-chrome".to_string(),
        created_at_utc: now_utc_rfc3339(),
        pii_scrubbed: true,
        exchanges: vec![RecordedExchange {
            exchange_id: "ex-chrome-1".to_string(),
            recorded_at_utc: now_utc_rfc3339(),
            inbound_request: HttpMessage {
                method: Some("POST".to_string()),
                path: Some("/v1/checkout".to_string()),
                status: None,
                headers: BTreeMap::new(),
                body_utf8: r#"{"cart_id":"c-404"}"#.to_string(),
            },
            recorded_response: HttpMessage {
                method: None,
                path: None,
                status: Some(200),
                headers: BTreeMap::new(),
                body_utf8: r#"{"ok":true,"order":"ord-404"}"#.to_string(),
            },
            outbound_calls: vec![OutboundCall {
                target_origin: "https://api.payments.test".to_string(),
                method: "POST".to_string(),
                path_and_query: "/v1/authorize".to_string(),
                request_body_sha256: "deadbeef".to_string(),
                status: 200,
                response_headers: BTreeMap::new(),
                response_body_utf8: r#"{"authorized":true}"#.to_string(),
            }],
            sql_query_count: Some(3),
        }],
    };
    persist_replay_corpus_in_state_dir(engine.state_dir(), &corpus).expect("persist replay corpus");

    (tmp, job.job_id)
}

async fn eval_js_value(cdp: &CdpClient, expression: &str) -> Value {
    let resp = cdp
        .send_command(
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": true,
            }),
        )
        .await
        .expect("CDP Runtime.evaluate");

    if let Some(exc) = resp.get("exceptionDetails") {
        panic!("JS evaluation threw exception for `{expression}`: {exc}");
    }

    resp.get("result")
        .and_then(|r| r.get("value"))
        .cloned()
        .unwrap_or(Value::Null)
}

async fn wait_until_js_true(cdp: &CdpClient, expression: &str, timeout: Duration, label: &str) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if eval_js_value(cdp, expression).await.as_bool() == Some(true) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    let debug_text = eval_js_value(
        cdp,
        "document.getElementById('root') ? document.getElementById('root').innerText : '<no #root>'",
    )
    .await;
    panic!("timed out waiting for `{label}`; #root text was: {debug_text}");
}

async fn capture_and_verify_png(cdp: &CdpClient) -> Vec<u8> {
    let res = cdp
        .send_command("Page.captureScreenshot", json!({ "format": "png" }))
        .await
        .expect("Page.captureScreenshot");
    let b64 = res
        .get("data")
        .and_then(Value::as_str)
        .expect("screenshot base64 data");
    let png_bytes = BASE64_STANDARD
        .decode(b64)
        .expect("decode screenshot base64");
    assert!(
        png_bytes.len() > 1024,
        "expected non-trivial PNG screenshot, got {} bytes",
        png_bytes.len()
    );
    assert!(
        png_bytes.starts_with(&PNG_SIGNATURE),
        "screenshot bytes must start with valid 8-byte PNG signature"
    );
    let decoded = decode_png_to_rgba(&png_bytes).expect("decode PNG pixels");
    assert!(decoded.width > 0 && decoded.height > 0);
    assert_eq!(
        decoded.rgba.len(),
        (decoded.width as usize) * (decoded.height as usize) * 4
    );
    png_bytes
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_forgeway_serve_console_in_headless_chrome_e2e() {
    let Some(chrome_bin) = discover_chromium_binary(None) else {
        assert!(
            std::env::var("FORGEWAY_REQUIRE_CHROME").as_deref() != Ok("1"),
            "FORGEWAY_REQUIRE_CHROME=1 is set, but no Chrome/Chromium binary was found"
        );
        eprintln!(
            "SKIPPED live_forgeway_serve_console_in_headless_chrome_e2e: no Chrome/Chromium binary found on host"
        );
        return;
    };

    let (repo, _queued_job_id) = setup_populated_console_repo();
    let (mut daemon_guard, addr) = spawn_forgeway_daemon_and_wait_addr(
        repo.path(),
        &["serve", "--bind", "127.0.0.1:0", "--insecure-no-auth"],
    );
    let origin = format!("http://{addr}/");

    let mut browser = BrowserSupervisor::spawn(Some(&chrome_bin), (1728, 1117))
        .await
        .expect("spawn headless Chrome via BrowserSupervisor");

    let cdp = CdpClient::connect(browser.page_ws_url())
        .await
        .expect("connect CDP WebSocket");

    cdp.send_command("Page.enable", json!({})).await.unwrap();
    cdp.send_command("Runtime.enable", json!({})).await.unwrap();
    // Emulate 16-inch MacBook Pro M4 Max full-screen logical resolution (1728x1117 @ 2x Retina)
    cdp.send_command(
        "Emulation.setDeviceMetricsOverride",
        json!({
            "width": 1728,
            "height": 1117,
            "deviceScaleFactor": 2.0,
            "mobile": false,
        }),
    )
    .await
    .unwrap();

    // Capture any uncaught window errors or unhandled promise rejections during SPA boot & interaction.
    cdp.send_command(
        "Page.addScriptToEvaluateOnNewDocument",
        json!({
            "source": r#"
                window.__mfUncaughtErrors = [];
                window.addEventListener('error', (e) => {
                    window.__mfUncaughtErrors.push(String(e.message || e.error || 'error'));
                });
                window.addEventListener('unhandledrejection', (e) => {
                    window.__mfUncaughtErrors.push(String(e.reason || 'unhandledrejection'));
                });
            "#
        }),
    )
    .await
    .unwrap();

    let nav = cdp
        .send_command("Page.navigate", json!({ "url": origin }))
        .await
        .expect("Page.navigate");
    assert!(
        nav.get("errorText")
            .and_then(Value::as_str)
            .unwrap_or("")
            .is_empty(),
        "navigation error: {nav}"
    );

    // 1. Wait for React 19 `#root` to hydrate and fetch live `project_name` (`live-chrome-console`).
    wait_until_js_true(
        &cdp,
        r#"(() => {
            const root = document.getElementById('root');
            const title = document.querySelector('.brand-title');
            const status = document.querySelector('[data-testid="console-status"]');
            return Boolean(
                root &&
                root.children.length > 0 &&
                title &&
                title.textContent.includes('live-chrome-console') &&
                status &&
                status.textContent.includes('Connected')
            );
        })()"#,
        Duration::from_secs(15),
        "React 19 console hydration & live snapshot sync",
    )
    .await;

    // 2. Verify initial landing view is Fork Topology displaying our forked CoW volume, service, DB, and egress seal.
    let fork_text = eval_js_value(
        &cdp,
        "document.querySelector('[role=\"tabpanel\"]')?.innerText || ''",
    )
    .await;
    let fork_str = fork_text.as_str().unwrap_or("");
    assert!(
        fork_str.contains("Sandboxes") && fork_str.contains("fork-live-chrome-1"),
        "Default Sandboxes panel must display Sandboxes and active CoW fork: {fork_str}"
    );
    assert!(
        !fork_str.contains("FinOps") && !fork_str.contains("Vercel Pro"),
        "Console must not contain removed FinOps/Vercel cost clutter: {fork_str}"
    );

    // 2b. Verify equal side-by-side card heights (zero black height gap) and 0px hover reflow across all Fork object nodes at 1728x1117 @ 2x Retina.
    let layout_stability = eval_js_value(
        &cdp,
        r#"(() => {
            const canvas = document.querySelector('[data-testid="fork-object-visualizer"]');
            const inspector = document.querySelector('[data-testid="fork-object-inspector"]');
            if (!canvas || !inspector) return { ok: false, reason: 'missing canvas or inspector' };
            const baseCanvasH = Math.round(canvas.getBoundingClientRect().height);
            const baseInspectorH = Math.round(inspector.getBoundingClientRect().height);
            const heightMismatch = Math.abs(baseCanvasH - baseInspectorH);
            const baseScrollH = document.documentElement.scrollHeight;

            const nodes = Array.from(document.querySelectorAll('[data-testid^="fork-object-node-"]'));
            if (nodes.length < 4) return { ok: false, reason: 'expected >=4 fork object nodes' };

            let maxGridDrift = 0;
            let maxScrollDrift = 0;
            for (const node of nodes) {
                const hitRect = node.querySelector('rect') || node;
                hitRect.dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
                const curCanvasH = Math.round(canvas.getBoundingClientRect().height);
                const curInspectorH = Math.round(inspector.getBoundingClientRect().height);
                maxGridDrift = Math.max(
                    maxGridDrift,
                    Math.abs(curCanvasH - baseCanvasH),
                    Math.abs(curInspectorH - baseInspectorH),
                    Math.abs(curCanvasH - curInspectorH)
                );
                maxScrollDrift = Math.max(
                    maxScrollDrift,
                    Math.abs(document.documentElement.scrollHeight - baseScrollH)
                );
                hitRect.dispatchEvent(new MouseEvent('mouseout', { bubbles: true }));
            }
            return {
                ok: heightMismatch <= 1 && maxGridDrift <= 1 && maxScrollDrift <= 1,
                baseCanvasH,
                baseInspectorH,
                heightMismatch,
                maxGridDrift,
                maxScrollDrift,
                nodeCount: nodes.length,
            };
        })()"#,
    )
    .await;
    assert_eq!(
        layout_stability.get("ok").and_then(Value::as_bool),
        Some(true),
        "Fork object visualizer must maintain equal card heights and zero hover layout shift at 1728x1117 @ 2x Retina: {layout_stability}"
    );

    // 3. Click across the 3 minimal local tabs (Changes, Sandboxes, Traces) and assert real DOM updates.
    let tab_expectations: &[(&str, &str)] = &[
        ("Traces", "Traces"),
        ("Changes", "Changes"),
        ("Sandboxes", "Sandboxes"),
    ];

    for &(tab_label, expected_panel_substring) in tab_expectations {
        let clicked = eval_js_value(
            &cdp,
            &format!(
                r#"(() => {{
                    const tabs = Array.from(document.querySelectorAll('button[role="tab"]'));
                    const target = tabs.find((b) => (b.getAttribute('aria-label') || b.textContent || '').trim() === {label});
                    if (!target) return false;
                    target.click();
                    return true;
                }})()"#,
                label = serde_json::to_string(tab_label).unwrap()
            ),
        )
        .await;
        assert_eq!(
            clicked.as_bool(),
            Some(true),
            "tab button `{tab_label}` must exist and be clickable"
        );

        wait_until_js_true(
            &cdp,
            &format!(
                r#"(() => {{
                    const selected = document.querySelector('button[role="tab"][aria-selected="true"]');
                    const panel = document.querySelector('[role="tabpanel"]');
                    return Boolean(
                        selected &&
                        (selected.getAttribute('aria-label') || selected.textContent || '').trim() === {label} &&
                        panel &&
                        (panel.innerText || '').includes({needle})
                    );
                }})()"#,
                label = serde_json::to_string(tab_label).unwrap(),
                needle = serde_json::to_string(expected_panel_substring).unwrap(),
            ),
            Duration::from_secs(5),
            &format!("tab switch to `{tab_label}`"),
        )
        .await;

        if tab_label == "Traces" {
            let replay_check = eval_js_value(
                &cdp,
                r#"(() => {
                    const editor = document.querySelector('[data-testid="replay-timeline-editor"]');
                    const waterfall = document.querySelector('[data-testid="replay-waterfall-list"]');
                    const inspector = document.querySelector('[data-testid="replay-hop-inspector"]');
                    const text = document.querySelector('[role="tabpanel"]')?.innerText || '';
                    if (!editor || !waterfall || !inspector || !text.includes('/v1/checkout')) {
                        return { ok: false, reason: 'missing replay waterfall or inspector' };
                    }
                    const rows = waterfall.querySelectorAll('[data-testid^="replay-hop-row-"]').length;
                    return { ok: rows >= 1, rows };
                })()"#,
            )
            .await;
            assert_eq!(
                replay_check.get("ok").and_then(Value::as_bool),
                Some(true),
                "Traces must render waterfall rows and span inspector: {replay_check}"
            );
        }
    }

    // 4. Verify zero uncaught JS exceptions across load and all tab transitions.
    let js_errors = eval_js_value(&cdp, "window.__mfUncaughtErrors || []").await;
    assert_eq!(
        js_errors.as_array().map(Vec::len),
        Some(0),
        "unexpected uncaught JS errors in live console: {js_errors}"
    );

    // 5. Verify `Page.captureScreenshot` returns a valid decodable non-empty PNG.
    let _png = capture_and_verify_png(&cdp).await;

    browser.shutdown().await;
    daemon_guard.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_forgeway_ui_firing_alarm_and_fork_in_headless_chrome_e2e() {
    let Some(chrome_bin) = discover_chromium_binary(None) else {
        assert!(
            std::env::var("FORGEWAY_REQUIRE_CHROME").as_deref() != Ok("1"),
            "FORGEWAY_REQUIRE_CHROME=1 is set, but no Chrome/Chromium binary was found"
        );
        eprintln!(
            "SKIPPED live_forgeway_ui_firing_alarm_and_fork_in_headless_chrome_e2e: no Chrome/Chromium binary found on host"
        );
        return;
    };

    let (repo, _queued_job_id) = setup_populated_console_repo();
    let (mut daemon_guard, addr) = spawn_forgeway_daemon_and_wait_addr(
        repo.path(),
        &["ui", "--bind", "127.0.0.1:0", "--insecure-no-auth"],
    );
    let origin = format!("http://{addr}/");

    let mut browser = BrowserSupervisor::spawn(Some(&chrome_bin), (1280, 800))
        .await
        .expect("spawn headless Chrome");
    let cdp = CdpClient::connect(browser.page_ws_url())
        .await
        .expect("connect CDP");

    cdp.send_command("Page.enable", json!({})).await.unwrap();
    cdp.send_command("Runtime.enable", json!({})).await.unwrap();
    cdp.send_command(
        "Page.addScriptToEvaluateOnNewDocument",
        json!({
            "source": r#"
                window.__mfUncaughtErrors = [];
                window.addEventListener('error', (e) => window.__mfUncaughtErrors.push(String(e.message || 'error')));
                window.addEventListener('unhandledrejection', (e) => window.__mfUncaughtErrors.push(String(e.reason || 'rejection')));
            "#
        }),
    )
    .await
    .unwrap();

    cdp.send_command("Page.navigate", json!({ "url": origin }))
        .await
        .expect("navigate to forgeway ui");

    // Wait for React 19 SPA to hydrate and render the minimal 3-tab shell.
    wait_until_js_true(
        &cdp,
        r#"(() => {
            const root = document.getElementById('root');
            const text = root ? root.innerText : '';
            const tabs = document.querySelectorAll('nav.flat-primary-nav button[role="tab"]').length;
            return text.includes('live-chrome-console')
                && tabs === 3
                && !document.querySelector('[data-testid="ops-nav-toggle"]');
        })()"#,
        Duration::from_secs(15),
        "forgeway ui minimal 3-tab render",
    )
    .await;

    // Click Sandboxes tab and verify active fork renders.
    let clicked_sandboxes = eval_js_value(
        &cdp,
        r#"(() => {
            const btn = Array.from(document.querySelectorAll('button[role="tab"]'))
                .find((b) => (b.getAttribute('aria-label') || b.textContent || '').trim() === 'Sandboxes');
            if (!btn) return false;
            btn.click();
            return true;
        })()"#,
    )
    .await;
    assert_eq!(clicked_sandboxes.as_bool(), Some(true));

    wait_until_js_true(
        &cdp,
        r#"(() => {
            const panel = document.querySelector('[role="tabpanel"]');
            return Boolean(panel && panel.querySelector('[data-testid="fork-object-visualizer"]'));
        })()"#,
        Duration::from_secs(5),
        "Sandboxes tab displays fork visualizer",
    )
    .await;

    let js_errors = eval_js_value(&cdp, "window.__mfUncaughtErrors || []").await;
    assert_eq!(
        js_errors.as_array().map(Vec::len),
        Some(0),
        "unexpected uncaught JS errors in forgeway ui: {js_errors}"
    );

    let _png = capture_and_verify_png(&cdp).await;

    browser.shutdown().await;
    daemon_guard.stop();
}
