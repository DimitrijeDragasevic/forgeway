//! Real Headless Chrome E2E tests driving the live compiled `makefast` binary (`makefast serve`
//! and `makefast ui`) over Chrome DevTools Protocol (CDP):
//!
//! 1. Pre-populates a temp repository with `makefast.toml` (`name = "live-chrome-console"`),
//!    an active CoW fork in SQLite `state.db`, a queued job in `jobs.db`, and a firing SLO alarm
//!    in `alarms.db`.
//! 2. Spawns the real compiled `makefast` binary (`makefast serve --bind 127.0.0.1:0` and
//!    `makefast ui --bind 127.0.0.1:0`) with RAII `ChildGuard` cleanup.
//! 3. Launches real local Google Chrome / Chromium headless via `mf_browser::BrowserSupervisor`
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
use mf_browser::{
    decode_png_to_rgba, discover_chromium_binary, BrowserSupervisor, CdpClient, PNG_SIGNATURE,
};
use mf_cli::{persist_replay_corpus_in_state_dir, MakefastEngine};
use mf_protocol::{
    now_utc_rfc3339, ApprovalMode, ForkHandle, GateAction, GateDecision, HttpMessage, JobKind,
    MaskingReport, OutboundCall, ProofRunSummary, RecordedExchange, ReplayCorpus, RiskLevel,
    StorageBackendKind,
};
use mf_telemetry::{ActiveAlarm, AlarmState};
use serde_json::{json, Value};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_makefast");

/// Drop guard guaranteeing spawned `makefast` child processes are always terminated and reaped.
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

/// Spawns `makefast --root <repo> <args...>` and waits until stderr prints `http://127.0.0.1:<port>`.
fn spawn_makefast_daemon_and_wait_addr(repo: &Path, args: &[&str]) -> (ChildGuard, SocketAddr) {
    let mut child = Command::new(BIN)
        .arg("--root")
        .arg(repo)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn makefast daemon");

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
                "makefast daemon exited before printing listening URL (stderr: {})",
                captured.join(" | ")
            )));
        }
    });

    let guard = ChildGuard::new(child);
    let addr = rx
        .recv_timeout(Duration::from_secs(15))
        .expect("timed out waiting for makefast daemon to bind")
        .expect("makefast daemon failed to start");

    (guard, addr)
}

/// Prepares a temp repository with `makefast.toml` (`name = "live-chrome-console"`) and
/// pre-populated SQLite state (active fork, firing SLO alarm, queued control job).
fn setup_populated_console_repo() -> (TempDir, String) {
    let tmp = TempDir::new().expect("tempdir");
    fs::write(
        tmp.path().join("makefast.toml"),
        r#"[project]
name = "live-chrome-console"
default_branch = "main"
cloud = "aws"

[approval]
mode = "ask"
"#,
    )
    .expect("write makefast.toml");

    let engine = MakefastEngine::open_or_default(tmp.path()).expect("open engine");

    let fork = ForkHandle {
        fork_id: "fork-live-chrome-1".to_string(),
        created_at_utc: now_utc_rfc3339(),
        source_dir: tmp.path().display().to_string(),
        fork_dir: tmp
            .path()
            .join(".makefast/forks/fork-live-chrome-1")
            .display()
            .to_string(),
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
async fn live_makefast_serve_console_in_headless_chrome_e2e() {
    let Some(chrome_bin) = discover_chromium_binary(None) else {
        eprintln!(
            "SKIPPED live_makefast_serve_console_in_headless_chrome_e2e: no Chrome/Chromium binary found on host"
        );
        return;
    };

    let (repo, queued_job_id) = setup_populated_console_repo();
    let (mut daemon_guard, addr) = spawn_makefast_daemon_and_wait_addr(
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
                status.textContent.includes('Synced live-chrome-console')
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
        fork_str.contains("Fork Topology") && fork_str.contains("fork-live-chrome-1"),
        "Default Fork panel must display Fork Topology and active CoW fork: {fork_str}"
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

    // 3. Click across primary workspace tabs (Runs & Replay, Branch & PR, Approvals, Forks) and Infrastructure views, asserting real DOM updates.
    let tab_expectations: &[(&str, bool, &str)] = &[
        ("Runs & Replay", false, "Replay Flow"),
        ("Branch & PR", false, "Branch & PR"),
        ("Approvals", false, "PR #404"),
        ("Forks", false, "Fork Topology"),
        ("Overview", true, "Queued VPC Control Plane Jobs"),
        ("Alarms", true, "Active SLO Alarms"),
        ("Metrics", true, "PromQL Query Builder Preview"),
        (
            "Cloud & Sizing",
            true,
            "Zero-Cloud-Spend Local AWS Sandbox Matrix",
        ),
    ];

    for &(tab_label, is_ops, expected_panel_substring) in tab_expectations {
        let clicked = eval_js_value(
            &cdp,
            &format!(
                r#"(() => {{
                    if ({is_ops}) {{
                        const opsBtn = document.querySelector('[data-testid="ops-nav-toggle"]');
                        if (opsBtn && opsBtn.getAttribute('aria-expanded') !== 'true') {{
                            opsBtn.click();
                        }}
                    }}
                    const tabs = Array.from(document.querySelectorAll('button[role="tab"]'));
                    const target = tabs.find((b) => (b.getAttribute('aria-label') || b.textContent || '').trim() === {label});
                    if (!target) return false;
                    target.click();
                    return true;
                }})()"#,
                is_ops = if is_ops { "true" } else { "false" },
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

        if tab_label == "Runs & Replay" {
            let replay_check = eval_js_value(
                &cdp,
                r#"(() => {
                    const editor = document.querySelector('[data-testid="replay-timeline-editor"]');
                    const diagramSvg = document.querySelector('[data-testid="replay-service-diagram"] svg');
                    const text = document.querySelector('[role="tabpanel"]')?.innerText || '';
                    if (!editor || !diagramSvg || !text.includes('/v1/checkout')) {
                        return { ok: false, reason: 'missing replay editor/diagram' };
                    }
                    const svgH = diagramSvg.getBoundingClientRect().height;
                    // Verify swimlane clips in each lane never overlap horizontally
                    let overlapFound = false;
                    for (const lane of Array.from(document.querySelectorAll('.replay-track-lane'))) {
                        const rects = Array.from(lane.querySelectorAll('.replay-clip'))
                            .map((el) => el.getBoundingClientRect())
                            .sort((a, b) => a.left - b.left);
                        for (let i = 1; i < rects.length; i += 1) {
                            if (rects[i].left < rects[i - 1].right - 1.5) {
                                overlapFound = true;
                            }
                        }
                    }
                    return { ok: svgH > 40 && svgH <= 240 && !overlapFound, svgH, overlapFound };
                })()"#,
            )
            .await;
            assert_eq!(
                replay_check.get("ok").and_then(Value::as_bool),
                Some(true),
                "Replay diagram must be compact and non-overlapping: {replay_check}"
            );
        }

        if tab_label == "Approvals" {
            let approvals_check = eval_js_value(
                &cdp,
                r#"Boolean(
                    document.querySelector('[data-testid="project-pr-list"]') &&
                    document.querySelector('[data-testid="selected-pr-inspector"]') &&
                    !document.querySelector('input[aria-label="Repository"]')
                )"#,
            )
            .await;
            assert_eq!(
                approvals_check.as_bool(),
                Some(true),
                "Approvals view must list project PRs without any org/repo Repository input"
            );
        }

        if tab_label == "Cloud & Sizing" {
            let emu_check = eval_js_value(
                &cdp,
                r#"(() => {
                    const svg = document.querySelector('[data-testid="aws-emulator-activity-chart"] svg');
                    if (!svg) return { ok: false };
                    const h = svg.getBoundingClientRect().height;
                    return { ok: h > 40 && h <= 270, h };
                })()"#,
            )
            .await;
            assert_eq!(
                emu_check.get("ok").and_then(Value::as_bool),
                Some(true),
                "AWS Emulator 9-service chart must stay compact at 1728x1117: {emu_check}"
            );
        }

        if tab_label == "Overview" {
            let overview_text = eval_js_value(
                &cdp,
                "document.querySelector('[role=\"tabpanel\"]')?.innerText || ''",
            )
            .await;
            let overview_str = overview_text.as_str().unwrap_or("");
            assert!(
                overview_str.contains(&queued_job_id),
                "Overview panel must display queued control job `{queued_job_id}`: {overview_str}"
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
async fn live_makefast_ui_firing_alarm_and_fork_in_headless_chrome_e2e() {
    let Some(chrome_bin) = discover_chromium_binary(None) else {
        eprintln!(
            "SKIPPED live_makefast_ui_firing_alarm_and_fork_in_headless_chrome_e2e: no Chrome/Chromium binary found on host"
        );
        return;
    };

    let (repo, _queued_job_id) = setup_populated_console_repo();
    let (mut daemon_guard, addr) = spawn_makefast_daemon_and_wait_addr(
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
        .expect("navigate to makefast ui");

    // Wait for React 19 SPA to hydrate, sync live project_name, and render the firing alarm alert banner.
    wait_until_js_true(
        &cdp,
        r#"(() => {
            const root = document.getElementById('root');
            const text = root ? root.innerText : '';
            return text.includes('live-chrome-console')
                && text.includes('Checkout 5xx SLO Breach')
                && text.includes('checkout-api');
        })()"#,
        Duration::from_secs(15),
        "makefast ui firing alarm banner render",
    )
    .await;

    // Open Ops menu, click Alarms tab, and verify the firing alarm ID renders in the table.
    let clicked_alarms = eval_js_value(
        &cdp,
        r#"(() => {
            const opsBtn = document.querySelector('[data-testid="ops-nav-toggle"]');
            if (opsBtn && opsBtn.getAttribute('aria-expanded') !== 'true') {
                opsBtn.click();
            }
            const btn = Array.from(document.querySelectorAll('button[role="tab"]'))
                .find((b) => (b.getAttribute('aria-label') || b.textContent || '').trim() === 'Alarms');
            if (!btn) return false;
            btn.click();
            return true;
        })()"#,
    )
    .await;
    assert_eq!(clicked_alarms.as_bool(), Some(true));

    wait_until_js_true(
        &cdp,
        r#"(() => {
            const panel = document.querySelector('[role="tabpanel"]');
            return Boolean(panel && panel.innerText.includes('alm-live-chrome-1'));
        })()"#,
        Duration::from_secs(5),
        "Alarms tab displays alm-live-chrome-1",
    )
    .await;

    let js_errors = eval_js_value(&cdp, "window.__mfUncaughtErrors || []").await;
    assert_eq!(
        js_errors.as_array().map(Vec::len),
        Some(0),
        "unexpected uncaught JS errors in makefast ui: {js_errors}"
    );

    let _png = capture_and_verify_png(&cdp).await;

    browser.shutdown().await;
    daemon_guard.stop();
}
