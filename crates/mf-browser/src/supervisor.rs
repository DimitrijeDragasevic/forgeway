//! Live headless Chromium / Google Chrome process supervisor, binary auto-discovery,
//! DevTools HTTP target resolver, and live Twin-Fork `DeFlaker` runner.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use http::header::{CONNECTION, HOST};
use http::{Method, Request};
use http_body_util::{BodyExt, Full};
use hyper_util::rt::TokioIo;
use mf_protocol::{BrowserPolicyConfig, BrowserProofReport};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

use crate::cdp::CdpClient;
use crate::deflaker::evaluate_twin_fork_browser_proof;
use crate::BrowserError;

const STARTUP_STDERR_TIMEOUT: Duration = Duration::from_secs(15);
const DEVTOOLS_HTTP_TIMEOUT: Duration = Duration::from_secs(5);

/// Discovers a runnable headless Chromium or Chrome binary on the current host.
///
/// Discovery priority:
/// 1. `explicit` path argument (direct path or executable name on `PATH`),
/// 2. `MAKEFAST_CHROME_BIN` environment variable,
/// 3. `chrome-headless-shell`, `chromium`, `chromium-browser`, `google-chrome` on `PATH`,
/// 4. `/Applications/Google Chrome.app/Contents/MacOS/Google Chrome` (and macOS Chromium),
/// 5. Playwright browser caches under `~/Library/Caches/ms-playwright` (macOS) and
///    `~/.cache/ms-playwright` (Linux).
#[must_use]
pub fn discover_chromium_binary(explicit: Option<&str>) -> Option<PathBuf> {
    if let Some(raw) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(found) = resolve_explicit_or_path(raw) {
            return Some(found);
        }
    }

    if let Ok(env_val) = std::env::var("MAKEFAST_CHROME_BIN") {
        let trimmed = env_val.trim();
        if !trimmed.is_empty() {
            if let Some(found) = resolve_explicit_or_path(trimmed) {
                return Some(found);
            }
        }
    }

    for candidate_name in [
        "chrome-headless-shell",
        "chromium",
        "chromium-browser",
        "google-chrome",
        "google-chrome-stable",
    ] {
        if let Some(found) = find_executable_on_path(candidate_name) {
            return Some(found);
        }
    }

    for well_known in [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/usr/bin/google-chrome",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
    ] {
        let path = Path::new(well_known);
        if is_executable_file(path) {
            return Some(path.to_path_buf());
        }
    }

    for cache_root in playwright_cache_roots() {
        if let Some(found) = search_playwright_cache(&cache_root) {
            return Some(found);
        }
    }

    None
}

/// Supervised headless Chromium / Google Chrome child process with isolated temporary
/// `--user-data-dir`, automatic DevTools WebSocket discovery, and RAII cleanup on drop.
pub struct BrowserSupervisor {
    binary_path: PathBuf,
    is_headless_shell: bool,
    debug_port: u16,
    browser_ws_url: String,
    initial_page_ws_url: String,
    child: Option<Child>,
    stderr_drain_task: Option<JoinHandle<()>>,
    _user_data_dir: TempDir,
}

impl BrowserSupervisor {
    /// Spawns an isolated headless Chrome or `chrome-headless-shell` instance bound to
    /// `--remote-debugging-port=0`, waits up to 15s for `DevTools listening on ws://...`,
    /// and resolves a page-level CDP WebSocket URL.
    pub async fn spawn(
        binary_path: Option<&Path>,
        viewport: (u32, u32),
    ) -> Result<Self, BrowserError> {
        let resolved_binary = match binary_path {
            Some(p) => {
                if is_executable_file(p) {
                    p.to_path_buf()
                } else if let Some(s) = p.to_str() {
                    discover_chromium_binary(Some(s)).ok_or_else(|| {
                        BrowserError::BinaryNotFound(format!(
                            "explicit browser binary '{}' does not exist",
                            p.display()
                        ))
                    })?
                } else {
                    return Err(BrowserError::BinaryNotFound(format!(
                        "browser binary '{}' not found",
                        p.display()
                    )));
                }
            }
            None => discover_chromium_binary(None).ok_or_else(|| {
                BrowserError::BinaryNotFound(
                    "no Chromium, Google Chrome, or Playwright browser binary found".to_string(),
                )
            })?,
        };

        let user_data_dir = TempDir::new().map_err(BrowserError::Io)?;
        let is_headless_shell = detect_headless_shell_binary(&resolved_binary);
        let args = build_supervisor_args(is_headless_shell, user_data_dir.path(), viewport);

        let mut cmd = Command::new(&resolved_binary);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|e| {
            BrowserError::ProcessSpawn(format!(
                "failed to spawn '{}': {e}",
                resolved_binary.display()
            ))
        })?;

        let stderr = child.stderr.take().ok_or_else(|| {
            BrowserError::ProcessSpawn("failed to capture browser child stderr".to_string())
        })?;

        let mut lines = BufReader::new(stderr).lines();
        let mut recent_stderr = Vec::new();

        let browser_ws_url = match tokio::time::timeout(STARTUP_STDERR_TIMEOUT, async {
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(ws) = extract_devtools_ws_url(&line) {
                    return Ok(ws);
                }
                if recent_stderr.len() < 20 {
                    recent_stderr.push(line);
                }
            }
            Err(BrowserError::ProcessSpawn(format!(
                "browser exited before printing DevTools listening URL (stderr: {})",
                recent_stderr.join(" | ")
            )))
        })
        .await
        {
            Ok(Ok(ws)) => ws,
            Ok(Err(err)) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                return Err(err);
            }
            Err(_) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                return Err(BrowserError::Timeout(format!(
                    "timed out after {:?} waiting for DevTools listening URL from '{}'",
                    STARTUP_STDERR_TIMEOUT,
                    resolved_binary.display()
                )));
            }
        };

        // Keep draining stderr in the background so the child never blocks on a full pipe.
        let stderr_drain_task = tokio::spawn(async move {
            while let Ok(Some(_)) = lines.next_line().await {}
        });

        let debug_port = parse_ws_port(&browser_ws_url).ok_or_else(|| {
            let _ = child.start_kill();
            BrowserError::ProcessSpawn(format!(
                "unable to parse port from DevTools WebSocket URL '{browser_ws_url}'"
            ))
        })?;

        let initial_page_ws_url =
            match resolve_or_create_page_target(debug_port, &browser_ws_url).await {
                Ok(ws) => ws,
                Err(err) => {
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                    stderr_drain_task.abort();
                    return Err(err);
                }
            };

        Ok(Self {
            binary_path: resolved_binary,
            is_headless_shell,
            debug_port,
            browser_ws_url,
            initial_page_ws_url,
            child: Some(child),
            stderr_drain_task: Some(stderr_drain_task),
            _user_data_dir: user_data_dir,
        })
    }

    /// Returns the resolved executable path used by this supervisor.
    #[must_use]
    pub fn binary_path(&self) -> &Path {
        &self.binary_path
    }

    /// Returns `true` when running upstream `chrome-headless-shell` rather than full Chrome.
    #[must_use]
    pub fn is_headless_shell(&self) -> bool {
        self.is_headless_shell
    }

    /// Returns the ephemeral loopback DevTools port chosen by the OS.
    #[must_use]
    pub fn debug_port(&self) -> u16 {
        self.debug_port
    }

    /// Returns the browser-level `ws://127.0.0.1:<port>/devtools/browser/...` WebSocket URL.
    #[must_use]
    pub fn browser_ws_url(&self) -> &str {
        &self.browser_ws_url
    }

    /// Returns the initial page-level `ws://127.0.0.1:<port>/devtools/page/...` WebSocket URL.
    #[must_use]
    pub fn page_ws_url(&self) -> &str {
        &self.initial_page_ws_url
    }

    /// Opens a fresh `about:blank` page target in this supervised browser and returns its
    /// `ws://127.0.0.1:<port>/devtools/page/...` WebSocket URL.
    pub async fn new_page_ws_url(&self) -> Result<String, BrowserError> {
        create_new_page_target(self.debug_port, &self.browser_ws_url).await
    }

    /// Cleanly closes the browser and awaits child process termination so zero zombie or
    /// helper processes remain.
    pub async fn shutdown(&mut self) {
        let _ = tokio::time::timeout(
            Duration::from_millis(800),
            send_browser_close(&self.browser_ws_url),
        )
        .await;

        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
        }

        if let Some(drain) = self.stderr_drain_task.take() {
            drain.abort();
            let _ = drain.await;
        }
    }
}

impl Drop for BrowserSupervisor {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.start_kill();
        }
        if let Some(drain) = self.stderr_drain_task.take() {
            drain.abort();
        }
    }
}

/// Spawns a live supervised headless Chromium / Chrome instance, opens isolated Twin-Fork
/// (`Base-1`, `Base-2`) and `Candidate` page targets, captures every route in `policy.routes`
/// with pixel-decoded PNG screenshots, and evaluates the `BrowserProofReport`.
pub async fn prove_routes_with_live_browser(
    policy: &BrowserPolicyConfig,
    base_origin: &str,
    cand_origin: &str,
    stubs: BTreeMap<String, (u16, String)>,
    fixed_epoch_ms: i64,
) -> Result<BrowserProofReport, BrowserError> {
    let explicit_path = policy.binary_path.as_deref().map(Path::new);
    let mut supervisor = BrowserSupervisor::spawn(
        explicit_path,
        (policy.viewport_width, policy.viewport_height),
    )
    .await?;

    let run_result = async {
        let base_ws_1 = supervisor.page_ws_url().to_string();
        let base_ws_2 = supervisor.new_page_ws_url().await?;
        let cand_ws = supervisor.new_page_ws_url().await?;

        let base_1_runs = {
            let client = CdpClient::connect_with_stubs(&base_ws_1, stubs.clone()).await?;
            let _ = client.send_command("Page.bringToFront", json!({})).await;
            client
                .capture_all_routes(base_origin, policy, fixed_epoch_ms)
                .await?
        };

        let base_2_runs = {
            let client = CdpClient::connect_with_stubs(&base_ws_2, stubs.clone()).await?;
            let _ = client.send_command("Page.bringToFront", json!({})).await;
            client
                .capture_all_routes(base_origin, policy, fixed_epoch_ms)
                .await?
        };

        let cand_runs = {
            let client = CdpClient::connect_with_stubs(&cand_ws, stubs).await?;
            let _ = client.send_command("Page.bringToFront", json!({})).await;
            client
                .capture_all_routes(cand_origin, policy, fixed_epoch_ms)
                .await?
        };

        evaluate_twin_fork_browser_proof(policy, &base_1_runs, Some(&base_2_runs), &cand_runs)
    }
    .await;

    supervisor.shutdown().await;
    run_result
}

fn detect_headless_shell_binary(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(|s| {
            let lower = s.to_ascii_lowercase();
            lower.contains("headless-shell") || lower.contains("headless_shell")
        })
        .unwrap_or(false)
}

fn build_supervisor_args(
    is_headless_shell: bool,
    user_data_dir: &Path,
    viewport: (u32, u32),
) -> Vec<String> {
    let mut args = Vec::with_capacity(24);
    if is_headless_shell {
        args.push("--headless".to_string());
        args.push("--deterministic-mode".to_string());
        args.push("--enable-begin-frame-control".to_string());
        args.push("--run-all-compositor-stages-before-draw".to_string());
        args.push("--use-gl=angle".to_string());
        args.push("--use-angle=swiftshader".to_string());
    } else {
        args.push("--headless=new".to_string());
        args.push("--disable-background-timer-throttling".to_string());
        args.push("--disable-backgrounding-occluded-windows".to_string());
        args.push("--disable-renderer-backgrounding".to_string());
        args.push("--disable-extensions".to_string());
        args.push("--disable-default-apps".to_string());
        args.push("--password-store=basic".to_string());
        args.push("--use-mock-keychain".to_string());
    }

    args.push("--remote-debugging-port=0".to_string());
    args.push("--remote-debugging-address=127.0.0.1".to_string());
    args.push(format!("--user-data-dir={}", user_data_dir.display()));
    args.push("--no-first-run".to_string());
    args.push("--no-default-browser-check".to_string());
    args.push("--disable-gpu".to_string());
    args.push("--hide-scrollbars".to_string());
    args.push("--mute-audio".to_string());
    args.push("--force-color-profile=srgb".to_string());
    args.push("--force-device-scale-factor=1".to_string());
    args.push("--font-render-hinting=none".to_string());
    args.push("--disable-lcd-text".to_string());
    args.push("--disable-background-networking".to_string());
    args.push("--disable-sync".to_string());
    args.push("--metrics-recording-only".to_string());
    if cfg!(target_os = "linux") {
        args.push("--no-sandbox".to_string());
    }
    args.push(format!("--window-size={},{}", viewport.0, viewport.1));
    args.push("about:blank".to_string());
    args
}

fn extract_devtools_ws_url(line: &str) -> Option<String> {
    let marker = "DevTools listening on ";
    let idx = line.find(marker)?;
    let url = line[idx + marker.len()..].trim();
    if url.starts_with("ws://") {
        Some(url.to_string())
    } else {
        None
    }
}

fn parse_ws_port(ws_url: &str) -> Option<u16> {
    let rest = ws_url.strip_prefix("ws://")?;
    let authority = rest.split('/').next()?;
    let port_str = authority.rsplit(':').next()?;
    port_str.parse::<u16>().ok()
}

async fn resolve_or_create_page_target(
    port: u16,
    browser_ws_url: &str,
) -> Result<String, BrowserError> {
    for _ in 0..10 {
        if let Ok((200, body)) = devtools_http_request(port, Method::GET, "/json/list").await {
            if let Ok(targets) = serde_json::from_slice::<Vec<Value>>(&body) {
                if let Some(ws) = find_page_ws_in_targets(&targets) {
                    return Ok(ws);
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    create_new_page_target(port, browser_ws_url).await
}

async fn create_new_page_target(port: u16, browser_ws_url: &str) -> Result<String, BrowserError> {
    for method in [Method::PUT, Method::GET] {
        if let Ok((status, body)) =
            devtools_http_request(port, method, "/json/new?about:blank").await
        {
            if (200..300).contains(&status) {
                if let Ok(obj) = serde_json::from_slice::<Value>(&body) {
                    if let Some(ws) = obj.get("webSocketDebuggerUrl").and_then(Value::as_str) {
                        return Ok(ws.to_string());
                    }
                }
            }
        }
    }

    // Fallback via CDP `Target.createTarget` on the browser-level WebSocket.
    let (mut ws, _) = tokio_tungstenite::connect_async(browser_ws_url).await?;
    let cmd = json!({
        "id": 1,
        "method": "Target.createTarget",
        "params": { "url": "about:blank" }
    });
    ws.send(Message::Text(cmd.to_string().into())).await?;
    while let Some(Ok(frame)) = ws.next().await {
        if let Message::Text(text) = frame {
            if let Ok(val) = serde_json::from_str::<Value>(&text) {
                if val.get("id").and_then(Value::as_u64) == Some(1) {
                    if let Some(target_id) = val
                        .get("result")
                        .and_then(|r| r.get("targetId"))
                        .and_then(Value::as_str)
                    {
                        let _ = ws.close(None).await;
                        return Ok(format!("ws://127.0.0.1:{port}/devtools/page/{target_id}"));
                    }
                }
            }
        }
    }

    Err(BrowserError::ProcessSpawn(
        "failed to create page target via /json/new or Target.createTarget".to_string(),
    ))
}

fn find_page_ws_in_targets(targets: &[Value]) -> Option<String> {
    targets
        .iter()
        .find(|t| {
            t.get("type").and_then(Value::as_str) == Some("page")
                && t.get("webSocketDebuggerUrl")
                    .and_then(Value::as_str)
                    .is_some()
        })
        .and_then(|t| t.get("webSocketDebuggerUrl"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

async fn devtools_http_request(
    port: u16,
    method: Method,
    path_and_query: &str,
) -> Result<(u16, Bytes), BrowserError> {
    tokio::time::timeout(DEVTOOLS_HTTP_TIMEOUT, async move {
        let stream = TcpStream::connect(("127.0.0.1", port)).await?;
        let _ = stream.set_nodelay(true);
        let io = TokioIo::new(stream);

        let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
            .await
            .map_err(|e| BrowserError::ProcessSpawn(format!("DevTools HTTP handshake: {e}")))?;

        tokio::spawn(async move {
            let _ = conn.await;
        });

        let authority = format!("127.0.0.1:{port}");
        let req = Request::builder()
            .method(method)
            .uri(path_and_query)
            .header(HOST, authority)
            .header(CONNECTION, "close")
            .body(Full::new(Bytes::new()))
            .map_err(|e| BrowserError::ProcessSpawn(format!("DevTools HTTP request build: {e}")))?;

        let resp = sender
            .send_request(req)
            .await
            .map_err(|e| BrowserError::ProcessSpawn(format!("DevTools HTTP send: {e}")))?;
        let status = resp.status().as_u16();
        let body = resp
            .into_body()
            .collect()
            .await
            .map_err(|e| BrowserError::ProcessSpawn(format!("DevTools HTTP body: {e}")))?
            .to_bytes();
        Ok((status, body))
    })
    .await
    .map_err(|_| BrowserError::Timeout(format!("DevTools HTTP {path_and_query} timed out")))?
}

async fn send_browser_close(browser_ws_url: &str) -> Result<(), BrowserError> {
    let (mut ws, _) = tokio_tungstenite::connect_async(browser_ws_url).await?;
    let cmd = json!({
        "id": 1,
        "method": "Browser.close",
        "params": {}
    });
    ws.send(Message::Text(cmd.to_string().into())).await?;
    let _ = ws.close(None).await;
    Ok(())
}

fn resolve_explicit_or_path(candidate: &str) -> Option<PathBuf> {
    let path = Path::new(candidate);
    if path.components().count() > 1 || path.is_absolute() {
        if is_executable_file(path) {
            return Some(path.to_path_buf());
        }
        return None;
    }
    find_executable_on_path(candidate)
}

fn find_executable_on_path(binary_name: &str) -> Option<PathBuf> {
    let path_os = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_os) {
        let candidate = dir.join(binary_name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn playwright_cache_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(pw_dir) = std::env::var("PLAYWRIGHT_BROWSERS_PATH") {
        if !pw_dir.trim().is_empty() && pw_dir.trim() != "0" {
            roots.push(PathBuf::from(pw_dir.trim()));
        }
    }
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        roots.push(home.join("Library/Caches/ms-playwright"));
        roots.push(home.join(".cache/ms-playwright"));
    }
    roots
}

fn search_playwright_cache(root: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(root).ok()?;
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|d| d.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name.starts_with("chromium"))
        })
        .collect();
    // Prefer newest versioned folder deterministically.
    dirs.sort();
    dirs.reverse();

    let relative_candidates = [
        "chrome-headless-shell-mac-arm64/chrome-headless-shell",
        "chrome-headless-shell-mac-x64/chrome-headless-shell",
        "chrome-linux/chrome-headless-shell",
        "chrome-headless-shell-linux64/chrome-headless-shell",
        "chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
        "chrome-mac/Chromium.app/Contents/MacOS/Chromium",
        "chrome-linux/chrome",
    ];

    for dir in dirs {
        for rel in relative_candidates {
            let candidate = dir.join(rel);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}
