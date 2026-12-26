//! Stateless `2026-07-28` Model Context Protocol (MCP) server over JSON-RPC 2.0
//! (line-delimited stdio and Streamable HTTP without stateful session IDs),
//! supporting constant-time Bearer token authentication, tool invocation audit hooks,
//! and all 25 typed Forgeway platform tools (12 focused Verification Oracle tools by default).

use std::convert::Infallible;
use std::future::Future;
use std::io::{BufRead, Read, Write};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use fw_gate::SignedChangeLogEntry;
use fw_protocol::{
    AutoMeasureRequest, AutoMeasureResponse, BrowserProofReport, BrowserProveRequest,
    CanarySloEvaluation, CiOptimizationReport, CiOptimizationRequest, CloudProvider,
    CompareBranchRequest, CompareBranchResponse, DashboardSnapshot, DriftAndImportReport,
    ExportProfileTestsRequest, ExportProfileTestsResponse, ForgewayOperations, ForkSpec,
    IncidentReport, InspectTraceRequest, InspectTraceResponse, ProofBundleInput, ProtocolError,
    ReplayTrafficRequest, SignedAuditReceipt, SqlProveRequest, SqlProveResponse,
    StackComponentEntry, TestReplayRequest, TestReplayResult, TestSourceInspection,
    TriForkProofReport, VerifyDiffMutationsRequest, VerifyDiffMutationsResponse,
    VerifyPropertiesRequest, VerifyPropertiesResponse,
};
use fw_telemetry::ActiveAlarm;
use http::{header, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch, Semaphore};
use tokio::task::{JoinHandle, JoinSet};

use crate::error::ForgeMcpError;
use crate::store::PrApprovalRecord;

/// Supported stateless Model Context Protocol revision.
pub const MCP_PROTOCOL_VERSION: &str = "2026-07-28";

/// Canonical `ui://` resource URI for the interactive Forgeway MCP App (`SEP-1865`).
pub const MCP_APP_RESOURCE_URI: &str = "ui://forgeway/console.html";

/// Official MCP Apps HTML profile MIME type (`@modelcontextprotocol/ext-apps`).
pub const MCP_APP_RESOURCE_MIME: &str = "text/html;profile=mcp-app";

/// Single-file air-gapped React + Vite MCP App HTML bundle embedded at compile time.
pub const MCP_APP_EMBEDDED_HTML: &str = include_str!("../../../ui/dist-mcp/mcp-app.html");

/// Maximum JSON-RPC 2.0 batch request array length accepted in a single call.
pub const MAX_JSONRPC_BATCH_LEN: usize = 32;

/// Maximum line length accepted by [`McpServer::serve_stdio`] (16 MiB).
pub const MAX_STDIO_LINE_BYTES: usize = 16 * 1024 * 1024;

const MAX_CONCURRENT_MCP_CONNECTIONS: usize = 256;
const MCP_HEADER_READ_TIMEOUT: Duration = Duration::from_secs(15);

const JSONRPC_PARSE_ERROR: i64 = -32700;
const JSONRPC_INVALID_REQUEST: i64 = -32600;
const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
const JSONRPC_INVALID_PARAMS: i64 = -32602;

/// Audit record emitted to [`McpToolObserver`] after every `tools/call` invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpToolCallEvent {
    pub tool_name: String,
    pub arguments_json: String,
    pub succeeded: bool,
    pub error_message: Option<String>,
}

/// Callback invoked synchronously after every MCP `tools/call` dispatch.
pub type McpToolObserver = Arc<dyn Fn(&McpToolCallEvent) + Send + Sync>;

/// Custom synchronous Bearer token validator for hosted MCP servers.
pub type McpBearerValidator = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Custom asynchronous Bearer token validator (e.g. live OIDC/JWKS verification) for hosted MCP servers.
pub type McpAsyncBearerValidator =
    Arc<dyn Fn(String) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

/// RFC 9728 OAuth 2.0 Protected Resource Metadata served at
/// `GET /.well-known/oauth-protected-resource`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthProtectedResourceMetadata {
    pub resource: String,
    pub authorization_servers: Vec<String>,
    pub bearer_methods_supported: Vec<String>,
}

/// Extended platform operations expanding [`McpServer`] from 6 core proof tools to either
/// the 12-tool Verification Oracle default or all 25 typed Forgeway platform tools
/// (`compare_branch`, `sql_prove`, `replay_traffic`, `browser_prove`, `inspect_trace`,
/// `verify_properties`, `verify_diff_mutations`, `status_snapshot`, `alarm_list`, `alarm_ack`,
/// `incident_list`, `changelog_list`, `pr_approve`, `stack_audit`, `policy_eval`, `drift_detect`,
/// `canary_eval`, `profile_auto_measure`, and `ci_optimize_pipeline`).
pub trait ForgewayPlatformExtensions: Send + Sync {
    /// Collects the live fleet [`DashboardSnapshot`] (`status_snapshot`).
    fn status_snapshot(&self) -> Result<DashboardSnapshot, ProtocolError>;

    /// Lists active (`active_only = true`) or all persisted [`ActiveAlarm`]s (`alarm_list`).
    fn alarm_list(&self, active_only: bool) -> Result<Vec<ActiveAlarm>, ProtocolError>;

    /// Acknowledges a firing alarm by `actor` (`alarm_ack`).
    fn alarm_ack(&self, alarm_id: &str, actor: &str) -> Result<ActiveAlarm, ProtocolError>;

    /// Lists up to `limit` recent [`IncidentReport`]s (`incident_list`).
    fn incident_list(&self, limit: usize) -> Result<Vec<IncidentReport>, ProtocolError>;

    /// Lists up to `limit` recent Ed25519-signed [`SignedChangeLogEntry`] records (`changelog_list`).
    fn changelog_list(&self, limit: usize) -> Result<Vec<SignedChangeLogEntry>, ProtocolError>;

    /// Records a human PR approval or rejection (`pr_approve`).
    fn pr_approve(
        &self,
        repo: &str,
        pr_number: u64,
        commit_sha: &str,
        actor: &str,
        approved: bool,
    ) -> Result<PrApprovalRecord, ProtocolError>;

    /// Returns and license/digest-audits the Forgeway Stack Catalogue (`stack_audit`).
    fn stack_audit(&self) -> Result<(bool, Vec<StackComponentEntry>), ProtocolError> {
        let entries = fw_drift::builtin_stack_catalogue();
        fw_drift::audit_catalogue_entries(&entries)?;
        Ok((true, entries))
    }

    /// Evaluates declarative CEL-subset policy rules against a JSON input document (`policy_eval`).
    fn policy_eval(
        &self,
        rules_json: &str,
        input_json: &str,
    ) -> Result<fw_drift::PolicyEvalReport, ProtocolError> {
        let rules: Vec<fw_drift::PolicyRule> = serde_json::from_str(rules_json)
            .map_err(|e| ProtocolError::Serialization(format!("invalid rules_json: {e}")))?;
        let doc: Value = serde_json::from_str(input_json)
            .map_err(|e| ProtocolError::Serialization(format!("invalid input_json: {e}")))?;
        Ok(fw_drift::evaluate_policies(&rules, &doc)?)
    }

    /// Detects brownfield cloud drift and generates `0-diff` OpenTofu `import` HCL (`drift_detect`).
    fn drift_detect(
        &self,
        cloud: CloudProvider,
        inventory_json: &str,
        tfstate_json: Option<&str>,
    ) -> Result<DriftAndImportReport, ProtocolError> {
        let live_resources = fw_drift::parse_cloud_inventory_json(inventory_json)?;
        Ok(fw_drift::detect_drift_and_generate_imports(
            cloud,
            &live_resources,
            tfstate_json,
        )?)
    }

    /// Evaluates a progressive canary rollout window (`Promote` / `Hold` / `Rollback`) (`canary_eval`).
    fn canary_eval(&self, window_json: &str) -> Result<CanarySloEvaluation, ProtocolError> {
        let window: fw_rollout::CanaryTelemetryWindow = serde_json::from_str(window_json)
            .map_err(|e| ProtocolError::Serialization(format!("invalid window_json: {e}")))?;
        Ok(fw_rollout::evaluate_canary_slo(&window))
    }

    /// Automatically explores git diffs, discovers HTTP routes & impacted TIA tests, optionally
    /// launches a sandboxed benchmark-synthesis agent, and runs dual-fork A/B profiling (`profile_auto_measure`).
    fn profile_auto_measure(
        &self,
        _req: AutoMeasureRequest,
    ) -> Result<AutoMeasureResponse, ProtocolError> {
        Err(ProtocolError::Operation(
            "profile_auto_measure requires a live ForgewayEngine workspace".to_string(),
        ))
    }

    /// Diagnoses CI pipeline bottlenecks, generates a faster parallel/cached workflow preserving all
    /// existing tests, and optionally verifies speedup across Dual CoW Forks (`ci_optimize_pipeline`).
    fn ci_optimize_pipeline(
        &self,
        _req: CiOptimizationRequest,
    ) -> Result<CiOptimizationReport, ProtocolError> {
        Err(ProtocolError::Operation(
            "ci_optimize_pipeline requires a live ForgewayEngine workspace".to_string(),
        ))
    }

    /// Unified Split-Plane branch comparison (`compare_branch`): Plane 1 correctness (tests,
    /// SQL/Postgres migration lock proof, replay, visual diff) + Plane 2 speed/traces + DSSE receipt.
    fn compare_branch(
        &self,
        _req: CompareBranchRequest,
    ) -> Result<CompareBranchResponse, ProtocolError> {
        Err(ProtocolError::Operation(
            "compare_branch requires a live ForgewayEngine workspace".to_string(),
        ))
    }

    /// Static SQL migration lock lint plus optional live SQLite or PostgreSQL (`pg_locks`) lock proof (`sql_prove`).
    fn sql_prove(&self, _req: SqlProveRequest) -> Result<SqlProveResponse, ProtocolError> {
        Err(ProtocolError::Operation(
            "sql_prove requires a live ForgewayEngine workspace".to_string(),
        ))
    }

    /// Tri-Fork differential HTTP traffic replay proof (`replay_traffic`).
    fn replay_traffic(
        &self,
        _req: ReplayTrafficRequest,
    ) -> Result<TriForkProofReport, ProtocolError> {
        Err(ProtocolError::Operation(
            "replay_traffic requires a live ForgewayEngine workspace".to_string(),
        ))
    }

    /// Deterministic Headless Chrome screenshot & DOM visual diff proof (`browser_prove`).
    fn browser_prove(
        &self,
        _req: BrowserProveRequest,
    ) -> Result<BrowserProofReport, ProtocolError> {
        Err(ProtocolError::Operation(
            "browser_prove requires a live ForgewayEngine workspace".to_string(),
        ))
    }

    /// Inspects recent branch comparison profiles, failure reasons, L7/SQL/CPU trace waterfalls,
    /// and active CoW sandboxes (`inspect_trace`).
    fn inspect_trace(
        &self,
        _req: InspectTraceRequest,
    ) -> Result<InspectTraceResponse, ProtocolError> {
        Err(ProtocolError::Operation(
            "inspect_trace requires a live ForgewayEngine workspace".to_string(),
        ))
    }

    /// Stateful choice-sequence API property exploration, post-state DB diffing, `[[invariants]]`,
    /// and concurrency race proving (`verify_properties`).
    fn verify_properties(
        &self,
        _req: VerifyPropertiesRequest,
    ) -> Result<VerifyPropertiesResponse, ProtocolError> {
        Err(ProtocolError::Operation(
            "verify_properties requires a live ForgewayEngine workspace".to_string(),
        ))
    }

    /// Parallel Copy-on-Write diff-scoped mutation adequacy verification (`verify_diff_mutations`).
    fn verify_diff_mutations(
        &self,
        _req: VerifyDiffMutationsRequest,
    ) -> Result<VerifyDiffMutationsResponse, ProtocolError> {
        Err(ProtocolError::Operation(
            "verify_diff_mutations requires a live ForgewayEngine workspace".to_string(),
        ))
    }

    /// App-only (`visibility: ["app"]`) full console snapshot for the interactive MCP App UI.
    fn ui_extended_snapshot(&self) -> Result<Value, ProtocolError> {
        let snapshot = self.status_snapshot()?;
        Ok(json!({
            "snapshot": snapshot,
            "active_alarms": [],
            "dashboards": [],
            "changelog": [],
            "pr_approvals": [],
            "push_subscriptions_count": 0,
            "feature_profiles": [],
            "replay_sessions": [],
        }))
    }

    /// App-only (`visibility: ["app"]`) workspace test source inspector for the MCP App workbench.
    fn ui_test_source(
        &self,
        _test_id: &str,
        _test_name: &str,
    ) -> Result<TestSourceInspection, ProtocolError> {
        Err(ProtocolError::Operation(
            "ui_test_source requires a live ForgewayEngine workspace".to_string(),
        ))
    }

    /// App-only (`visibility: ["app"]`) single-test sandbox replay runner for the MCP App workbench.
    fn ui_replay_test(&self, _req: TestReplayRequest) -> Result<TestReplayResult, ProtocolError> {
        Err(ProtocolError::Operation(
            "ui_replay_test requires a live ForgewayEngine workspace".to_string(),
        ))
    }

    /// App-only (`visibility: ["app"]`) verified test exporter for the MCP App workbench.
    fn ui_export_tests(
        &self,
        _req: ExportProfileTestsRequest,
    ) -> Result<ExportProfileTestsResponse, ProtocolError> {
        Err(ProtocolError::Operation(
            "ui_export_tests requires a live ForgewayEngine workspace".to_string(),
        ))
    }
}

/// Tool surface profile exposed by [`McpServer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpToolProfile {
    /// 6 minimal `ForgewayOperations` core proof tools (`McpServer::new`).
    CoreOnly,
    /// 12 focused Verification Oracle tools for AI coding agents (`forgeway mcp` default):
    /// `fork_create`, `fork_list`, `fork_destroy`, `compare_branch`, `sql_prove`,
    /// `replay_traffic`, `browser_prove`, `inspect_trace`, `verify_properties`,
    /// `verify_diff_mutations`, `receipt_verify`, `status_snapshot`.
    VerificationOracle,
    /// Full enterprise platform surface (all core + verification oracle + ops/platform tools).
    FullPlatform,
}

/// Stateless `2026-07-28` MCP server dispatching typed tool invocations to `O`
/// (and optional [`ForgewayPlatformExtensions`]).
pub struct McpServer<O: ForgewayOperations> {
    ops: Arc<O>,
    bearer_token: Option<String>,
    bearer_validator: Option<McpBearerValidator>,
    async_bearer_validator: Option<McpAsyncBearerValidator>,
    oauth_resource_metadata: Option<OAuthProtectedResourceMetadata>,
    platform_extensions: Option<Arc<dyn ForgewayPlatformExtensions>>,
    tool_profile: McpToolProfile,
    ui_app_tools_enabled: bool,
    tool_observer: Option<McpToolObserver>,
}

impl<O: ForgewayOperations> std::fmt::Debug for McpServer<O> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpServer")
            .field(
                "bearer_auth_enabled",
                &(self.bearer_token.is_some()
                    || self.bearer_validator.is_some()
                    || self.async_bearer_validator.is_some()),
            )
            .field(
                "oauth_resource_metadata_enabled",
                &self.oauth_resource_metadata.is_some(),
            )
            .field(
                "platform_extensions_enabled",
                &self.platform_extensions.is_some(),
            )
            .field("tool_observer_enabled", &self.tool_observer.is_some())
            .finish_non_exhaustive()
    }
}

impl<O: ForgewayOperations> McpServer<O> {
    /// Creates a new stateless MCP server backed by `ops`.
    pub fn new(ops: Arc<O>) -> Self {
        Self {
            ops,
            bearer_token: None,
            bearer_validator: None,
            async_bearer_validator: None,
            oauth_resource_metadata: None,
            platform_extensions: None,
            tool_profile: McpToolProfile::CoreOnly,
            ui_app_tools_enabled: false,
            tool_observer: None,
        }
    }

    /// Requires constant-time `Authorization: Bearer <token>` verification on `POST /mcp`.
    pub fn with_bearer_token(mut self, token: impl Into<String>) -> Self {
        self.bearer_token = Some(token.into());
        self
    }

    /// Configures RFC 9728 OAuth 2.0 Protected Resource Metadata served at
    /// `GET /.well-known/oauth-protected-resource`.
    pub fn with_oauth_resource_metadata(
        mut self,
        issuer_url: impl Into<String>,
        resource_url: impl Into<String>,
    ) -> Self {
        self.oauth_resource_metadata = Some(OAuthProtectedResourceMetadata {
            resource: resource_url.into(),
            authorization_servers: vec![issuer_url.into()],
            bearer_methods_supported: vec!["header".to_string()],
        });
        self
    }

    /// Attaches a dynamic Bearer validator (such as an OAuth 2.0 / OIDC JWT verifier)
    /// evaluated alongside any configured static CI `bearer_token` on `POST /mcp`.
    pub fn with_bearer_validator(
        mut self,
        validator: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    ) -> Self {
        self.bearer_validator = Some(validator);
        self
    }

    /// Attaches an asynchronous dynamic Bearer validator (such as live OIDC/JWKS JWT verification)
    /// evaluated on every authenticated MCP HTTP request.
    pub fn with_async_bearer_validator<F, Fut>(mut self, validator: F) -> Self
    where
        F: Fn(String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = bool> + Send + 'static,
    {
        self.async_bearer_validator = Some(Arc::new(move |tok| Box::pin(validator(tok))));
        self
    }

    /// Attaches [`ForgewayPlatformExtensions`] in focused **Verification Oracle** mode
    /// (the default for `forgeway mcp` — 12 crisp verification tools for coding agents).
    pub fn with_verification_oracle(
        mut self,
        extensions: Arc<dyn ForgewayPlatformExtensions>,
    ) -> Self {
        self.platform_extensions = Some(extensions);
        self.tool_profile = McpToolProfile::VerificationOracle;
        self
    }

    /// Attaches [`ForgewayPlatformExtensions`] in full enterprise platform mode
    /// (`forgeway mcp --platform-tools` — all core, oracle, and enterprise ops tools).
    pub fn with_platform_extensions(
        mut self,
        extensions: Arc<dyn ForgewayPlatformExtensions>,
    ) -> Self {
        self.platform_extensions = Some(extensions);
        self.tool_profile = McpToolProfile::FullPlatform;
        self
    }

    /// Enables app-only (`_meta.ui.visibility = ["app"]`) interactive UI workbench tools
    /// (`ui_extended_snapshot`, `ui_test_source`, `ui_replay_test`, `ui_auto_measure`,
    /// `ui_export_tests`) for MCP Apps hosts (Antigravity, Claude App, Codex App) while keeping
    /// them hidden from the LLM's model-facing tool catalog.
    pub fn with_ui_app_tools(mut self, enabled: bool) -> Self {
        self.ui_app_tools_enabled = enabled;
        self
    }

    /// Registers an audit observer callback invoked after every `tools/call` invocation.
    pub fn with_tool_observer<F>(mut self, observer: F) -> Self
    where
        F: Fn(&McpToolCallEvent) + Send + Sync + 'static,
    {
        self.tool_observer = Some(Arc::new(observer));
        self
    }

    /// Returns a reference to the underlying operations implementation.
    pub fn ops(&self) -> &Arc<O> {
        &self.ops
    }

    /// Evaluates a raw JSON-RPC 2.0 payload string.
    ///
    /// Returns `None` for JSON-RPC notifications (messages without an `"id"` field,
    /// such as `notifications/initialized`) and `Some(serialized_json)` for requests
    /// or parse/validation errors.
    pub fn handle_jsonrpc_str(&self, raw: &str) -> Option<String> {
        let parsed: Value = match serde_json::from_str(raw) {
            Ok(val) => val,
            Err(err) => {
                let resp = jsonrpc_error(
                    Value::Null,
                    JSONRPC_PARSE_ERROR,
                    format!("Parse error: {err}"),
                );
                return Some(serialize_single_line(&resp));
            }
        };

        match parsed {
            Value::Object(obj) => self
                .handle_single_object(obj)
                .map(|resp| serialize_single_line(&resp)),
            Value::Array(items) => {
                if items.is_empty() {
                    let resp = jsonrpc_error(
                        Value::Null,
                        JSONRPC_INVALID_REQUEST,
                        "Invalid Request: empty batch",
                    );
                    return Some(serialize_single_line(&resp));
                }
                if items.len() > MAX_JSONRPC_BATCH_LEN {
                    let resp = jsonrpc_error(
                        Value::Null,
                        JSONRPC_INVALID_REQUEST,
                        format!(
                            "Invalid Request: batch length {} exceeds maximum of {MAX_JSONRPC_BATCH_LEN}",
                            items.len()
                        ),
                    );
                    return Some(serialize_single_line(&resp));
                }
                let mut batch_out = Vec::new();
                for item in items {
                    match item {
                        Value::Object(obj) => {
                            if let Some(resp) = self.handle_single_object(obj) {
                                batch_out.push(resp);
                            }
                        }
                        _ => batch_out.push(jsonrpc_error(
                            Value::Null,
                            JSONRPC_INVALID_REQUEST,
                            "Invalid Request: batch element must be an object",
                        )),
                    }
                }
                if batch_out.is_empty() {
                    None
                } else {
                    Some(serialize_single_line(&Value::Array(batch_out)))
                }
            }
            _ => {
                let resp = jsonrpc_error(
                    Value::Null,
                    JSONRPC_INVALID_REQUEST,
                    "Invalid Request: expected JSON object",
                );
                Some(serialize_single_line(&resp))
            }
        }
    }

    fn handle_single_object(&self, obj: Map<String, Value>) -> Option<Value> {
        let has_id = obj.contains_key("id");
        let id = obj.get("id").cloned().unwrap_or(Value::Null);

        let jsonrpc_ok = obj.get("jsonrpc").and_then(Value::as_str) == Some("2.0");
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            if !has_id {
                return None;
            }
            return Some(jsonrpc_error(
                id,
                JSONRPC_INVALID_REQUEST,
                "Invalid Request: missing string 'method'",
            ));
        };

        if !jsonrpc_ok {
            if !has_id {
                return None;
            }
            return Some(jsonrpc_error(
                id,
                JSONRPC_INVALID_REQUEST,
                "Invalid Request: 'jsonrpc' must be '2.0'",
            ));
        }

        // JSON-RPC 2.0 notifications omit `id` (also tolerate `"id": null` on `notifications/*`).
        if !has_id || (id.is_null() && method.starts_with("notifications/")) {
            return None;
        }

        let params = obj.get("params").cloned();

        match method {
            "initialize" => {
                let negotiated_version = negotiate_mcp_protocol_version(params.as_ref());
                Some(jsonrpc_ok_response(
                    id,
                    json!({
                        "protocolVersion": negotiated_version,
                        "capabilities": {
                            "tools": {
                                "listChanged": false
                            },
                            "resources": {
                                "listChanged": false
                            },
                            "extensions": {
                                "io.modelcontextprotocol/ui": {
                                    "mimeTypes": [MCP_APP_RESOURCE_MIME]
                                }
                            }
                        },
                        "serverInfo": {
                            "name": "forgeway",
                            "version": "1.0.0"
                        }
                    }),
                ))
            }
            "ping" => Some(jsonrpc_ok_response(id, json!({}))),
            "resources/list" => Some(jsonrpc_ok_response(
                id,
                json!({
                    "resources": [mcp_app_resource_descriptor()]
                }),
            )),
            "resources/read" => Some(handle_resources_read(id, params)),
            "tools/list" => Some(jsonrpc_ok_response(
                id,
                json!({
                    "tools": tool_definitions_for_profile_with_options(
                        self.tool_profile,
                        self.ui_app_tools_enabled && self.platform_extensions.is_some(),
                    )
                }),
            )),
            "tools/call" => Some(self.handle_tools_call(id, params)),
            _ => Some(jsonrpc_error(
                id,
                JSONRPC_METHOD_NOT_FOUND,
                format!("Method not found: {method}"),
            )),
        }
    }

    fn handle_tools_call(&self, id: Value, params: Option<Value>) -> Value {
        let Some(Value::Object(mut params_obj)) = params else {
            return jsonrpc_error(
                id,
                JSONRPC_INVALID_PARAMS,
                "Invalid params: 'tools/call' requires a params object",
            );
        };

        let Some(tool_name) = params_obj
            .remove("name")
            .and_then(|v| v.as_str().map(str::to_owned))
        else {
            return jsonrpc_error(
                id,
                JSONRPC_INVALID_PARAMS,
                "Invalid params: missing string 'name'",
            );
        };

        let raw_args = params_obj
            .remove("arguments")
            .unwrap_or_else(|| Value::Object(Map::new()));
        let redacted_args = redact_sensitive_json_value(&raw_args);
        let arguments_json =
            serde_json::to_string(&redacted_args).unwrap_or_else(|_| "{}".to_string());

        let outcome = self.dispatch_tool(&tool_name, raw_args);

        if let Some(observer) = &self.tool_observer {
            let (succeeded, error_message) = match &outcome {
                Ok(Ok(_)) => (true, None),
                Ok(Err(domain_err)) => (false, Some(domain_err.to_string())),
                Err(param_err) => (false, Some(param_err.clone())),
            };
            observer(&McpToolCallEvent {
                tool_name: tool_name.clone(),
                arguments_json,
                succeeded,
                error_message,
            });
        }

        match outcome {
            Ok(Ok(structured)) => {
                let pretty_json =
                    serde_json::to_string_pretty(&structured).unwrap_or_else(|_| "{}".to_string());
                jsonrpc_ok_response(
                    id,
                    json!({
                        "content": [
                            {
                                "type": "text",
                                "text": pretty_json
                            }
                        ],
                        "structuredContent": structured,
                        "isError": false
                    }),
                )
            }
            Ok(Err(domain_err)) => jsonrpc_ok_response(
                id,
                json!({
                    "content": [
                        {
                            "type": "text",
                            "text": domain_err.to_string()
                        }
                    ],
                    "isError": true
                }),
            ),
            Err(param_err_msg) => jsonrpc_error(id, JSONRPC_INVALID_PARAMS, param_err_msg),
        }
    }

    /// Outer `Result`: `Err(String)` indicates JSON-RPC `-32602` invalid params/unknown tool.
    /// Inner `Result`: `Err(ProtocolError)` indicates tool domain failure (`isError: true`).
    fn dispatch_tool(
        &self,
        tool_name: &str,
        raw_args: Value,
    ) -> Result<Result<Value, ProtocolError>, String> {
        match tool_name {
            "fork_create" => {
                let spec: ForkSpec = serde_json::from_value(raw_args)
                    .map_err(|e| format!("Invalid params for 'fork_create': {e}"))?;
                Ok(self
                    .ops
                    .fork_create(spec)
                    .and_then(|handle| to_value_or_protocol_err(&handle)))
            }
            "fork_list" => {
                if !raw_args.is_object() && !raw_args.is_null() {
                    return Err(
                        "Invalid params for 'fork_list': expected object or empty arguments"
                            .to_string(),
                    );
                }
                Ok(self.ops.fork_list().map(|forks| json!({ "forks": forks })))
            }
            "fork_destroy" => {
                let args: ForkDestroyArgs = serde_json::from_value(raw_args)
                    .map_err(|e| format!("Invalid params for 'fork_destroy': {e}"))?;
                let fork_id = args.fork_id;
                Ok(self
                    .ops
                    .fork_destroy(&fork_id)
                    .map(|removed| json!({ "fork_id": fork_id, "removed": removed })))
            }
            "plan_score" => {
                if self.tool_profile == McpToolProfile::VerificationOracle {
                    return Err(
                        "Unknown tool in Verification Oracle mode: plan_score (start with `forgeway mcp --platform-tools` for enterprise platform tools)"
                            .to_string(),
                    );
                }
                let args: PlanScoreArgs = serde_json::from_value(raw_args)
                    .map_err(|e| format!("Invalid params for 'plan_score': {e}"))?;
                Ok(self
                    .ops
                    .plan_score(&args.plan_json)
                    .and_then(|report| to_value_or_protocol_err(&report)))
            }
            "prove_evaluate" => {
                if self.tool_profile == McpToolProfile::VerificationOracle {
                    return Err(
                        "Unknown tool in Verification Oracle mode: prove_evaluate (start with `forgeway mcp --platform-tools` for enterprise platform tools)"
                            .to_string(),
                    );
                }
                let bundle: ProofBundleInput = serde_json::from_value(raw_args)
                    .map_err(|e| format!("Invalid params for 'prove_evaluate': {e}"))?;
                Ok(self
                    .ops
                    .prove_evaluate(bundle)
                    .map(|(decision, receipt, comment_markdown)| {
                        json!({
                            "decision": decision,
                            "receipt": receipt,
                            "comment_markdown": comment_markdown
                        })
                    }))
            }
            "receipt_verify" => {
                let args: ReceiptVerifyArgs = serde_json::from_value(raw_args)
                    .map_err(|e| format!("Invalid params for 'receipt_verify': {e}"))?;
                let receipt_id = args.receipt.receipt_id.clone();
                Ok(self
                    .ops
                    .receipt_verify(&args.receipt, &args.public_key_hex)
                    .map(|verified| json!({ "receipt_id": receipt_id, "verified": verified })))
            }
            other => {
                let Some(ext) = &self.platform_extensions else {
                    return Err(format!("Unknown tool: {other}"));
                };
                Self::dispatch_platform_tool(
                    ext.as_ref(),
                    self.tool_profile,
                    self.ui_app_tools_enabled,
                    other,
                    raw_args,
                )
            }
        }
    }

    fn dispatch_platform_tool(
        ext: &dyn ForgewayPlatformExtensions,
        profile: McpToolProfile,
        ui_app_tools_enabled: bool,
        tool_name: &str,
        raw_args: Value,
    ) -> Result<Result<Value, ProtocolError>, String> {
        let is_ui_app_tool = matches!(
            tool_name,
            "ui_extended_snapshot"
                | "ui_test_source"
                | "ui_replay_test"
                | "ui_auto_measure"
                | "ui_export_tests"
        );
        if is_ui_app_tool && !ui_app_tools_enabled {
            return Err(format!(
                "Unknown tool: {tool_name} (start with `forgeway mcp --ui-apps` to enable MCP App workbench tools)"
            ));
        }

        let is_oracle_tool = matches!(
            tool_name,
            "status_snapshot"
                | "compare_branch"
                | "sql_prove"
                | "replay_traffic"
                | "browser_prove"
                | "inspect_trace"
                | "verify_properties"
                | "verify_diff_mutations"
        ) || (is_ui_app_tool && ui_app_tools_enabled);
        if profile == McpToolProfile::VerificationOracle && !is_oracle_tool {
            return Err(format!(
                "Unknown tool in Verification Oracle mode: {tool_name} (start with `forgeway mcp --platform-tools` for enterprise platform tools)"
            ));
        }

        match tool_name {
            "compare_branch" => {
                let req: CompareBranchRequest = if raw_args.is_null() {
                    CompareBranchRequest::default()
                } else {
                    serde_json::from_value(raw_args)
                        .map_err(|e| format!("Invalid params for 'compare_branch': {e}"))?
                };
                Ok(ext
                    .compare_branch(req)
                    .and_then(|res| to_value_or_protocol_err(&res)))
            }
            "sql_prove" => {
                let req: SqlProveRequest = serde_json::from_value(raw_args)
                    .map_err(|e| format!("Invalid params for 'sql_prove': {e}"))?;
                Ok(ext
                    .sql_prove(req)
                    .and_then(|res| to_value_or_protocol_err(&res)))
            }
            "replay_traffic" => {
                let req: ReplayTrafficRequest = serde_json::from_value(raw_args)
                    .map_err(|e| format!("Invalid params for 'replay_traffic': {e}"))?;
                Ok(ext
                    .replay_traffic(req)
                    .and_then(|res| to_value_or_protocol_err(&res)))
            }
            "browser_prove" => {
                let req: BrowserProveRequest = serde_json::from_value(raw_args)
                    .map_err(|e| format!("Invalid params for 'browser_prove': {e}"))?;
                Ok(ext
                    .browser_prove(req)
                    .and_then(|res| to_value_or_protocol_err(&res)))
            }
            "inspect_trace" => {
                let req: InspectTraceRequest = if raw_args.is_null() {
                    InspectTraceRequest::default()
                } else {
                    serde_json::from_value(raw_args)
                        .map_err(|e| format!("Invalid params for 'inspect_trace': {e}"))?
                };
                Ok(ext
                    .inspect_trace(req)
                    .and_then(|res| to_value_or_protocol_err(&res)))
            }
            "verify_properties" => {
                let req: VerifyPropertiesRequest = if raw_args.is_null() {
                    VerifyPropertiesRequest::default()
                } else {
                    serde_json::from_value(raw_args)
                        .map_err(|e| format!("Invalid params for 'verify_properties': {e}"))?
                };
                Ok(ext
                    .verify_properties(req)
                    .and_then(|res| to_value_or_protocol_err(&res)))
            }
            "verify_diff_mutations" => {
                let req: VerifyDiffMutationsRequest = if raw_args.is_null() {
                    VerifyDiffMutationsRequest::default()
                } else {
                    serde_json::from_value(raw_args)
                        .map_err(|e| format!("Invalid params for 'verify_diff_mutations': {e}"))?
                };
                Ok(ext
                    .verify_diff_mutations(req)
                    .and_then(|res| to_value_or_protocol_err(&res)))
            }
            "status_snapshot" => {
                if !raw_args.is_object() && !raw_args.is_null() {
                    return Err(
                        "Invalid params for 'status_snapshot': expected object or empty arguments"
                            .to_string(),
                    );
                }
                Ok(ext
                    .status_snapshot()
                    .and_then(|snap| to_value_or_protocol_err(&snap)))
            }
            "alarm_list" => {
                let args: AlarmListArgs = if raw_args.is_null() {
                    AlarmListArgs::default()
                } else {
                    serde_json::from_value(raw_args)
                        .map_err(|e| format!("Invalid params for 'alarm_list': {e}"))?
                };
                Ok(ext
                    .alarm_list(args.active_only.unwrap_or(false))
                    .map(|alarms| json!({ "alarms": alarms })))
            }
            "alarm_ack" => {
                let args: AlarmAckArgs = serde_json::from_value(raw_args)
                    .map_err(|e| format!("Invalid params for 'alarm_ack': {e}"))?;
                Ok(ext
                    .alarm_ack(&args.alarm_id, &args.actor)
                    .and_then(|alarm| to_value_or_protocol_err(&alarm)))
            }
            "incident_list" => {
                let args: ListLimitArgs = if raw_args.is_null() {
                    ListLimitArgs::default()
                } else {
                    serde_json::from_value(raw_args)
                        .map_err(|e| format!("Invalid params for 'incident_list': {e}"))?
                };
                let limit = args.limit.unwrap_or(50).min(1_000);
                Ok(ext
                    .incident_list(limit)
                    .map(|incidents| json!({ "incidents": incidents })))
            }
            "changelog_list" => {
                let args: ListLimitArgs = if raw_args.is_null() {
                    ListLimitArgs::default()
                } else {
                    serde_json::from_value(raw_args)
                        .map_err(|e| format!("Invalid params for 'changelog_list': {e}"))?
                };
                let limit = args.limit.unwrap_or(50).min(1_000);
                Ok(ext
                    .changelog_list(limit)
                    .map(|entries| json!({ "entries": entries })))
            }
            "pr_approve" => {
                let args: PrApproveArgs = serde_json::from_value(raw_args)
                    .map_err(|e| format!("Invalid params for 'pr_approve': {e}"))?;
                Ok(ext
                    .pr_approve(
                        &args.repo,
                        args.pr_number,
                        &args.commit_sha,
                        &args.actor,
                        args.approved,
                    )
                    .and_then(|rec| to_value_or_protocol_err(&rec)))
            }
            "stack_audit" => {
                if !raw_args.is_object() && !raw_args.is_null() {
                    return Err(
                        "Invalid params for 'stack_audit': expected object or empty arguments"
                            .to_string(),
                    );
                }
                Ok(ext.stack_audit().map(|(passed, components)| {
                    json!({
                        "passed": passed,
                        "component_count": components.len(),
                        "components": components,
                    })
                }))
            }
            "policy_eval" => {
                let args: PolicyEvalArgs = serde_json::from_value(raw_args)
                    .map_err(|e| format!("Invalid params for 'policy_eval': {e}"))?;
                Ok(ext
                    .policy_eval(&args.rules_json, &args.input_json)
                    .and_then(|report| to_value_or_protocol_err(&report)))
            }
            "drift_detect" => {
                let args: DriftDetectArgs = serde_json::from_value(raw_args)
                    .map_err(|e| format!("Invalid params for 'drift_detect': {e}"))?;
                Ok(ext
                    .drift_detect(
                        args.cloud,
                        &args.inventory_json,
                        args.tfstate_json.as_deref(),
                    )
                    .and_then(|report| to_value_or_protocol_err(&report)))
            }
            "canary_eval" => {
                let args: CanaryEvalArgs = serde_json::from_value(raw_args)
                    .map_err(|e| format!("Invalid params for 'canary_eval': {e}"))?;
                Ok(ext
                    .canary_eval(&args.window_json)
                    .and_then(|eval| to_value_or_protocol_err(&eval)))
            }
            "profile_auto_measure" => {
                let req: AutoMeasureRequest = if raw_args.is_null() {
                    AutoMeasureRequest::default()
                } else {
                    serde_json::from_value(raw_args)
                        .map_err(|e| format!("Invalid params for 'profile_auto_measure': {e}"))?
                };
                Ok(ext
                    .profile_auto_measure(req)
                    .and_then(|res| to_value_or_protocol_err(&res)))
            }
            "ci_optimize_pipeline" => {
                let req: CiOptimizationRequest = if raw_args.is_null() {
                    CiOptimizationRequest::default()
                } else {
                    serde_json::from_value(raw_args)
                        .map_err(|e| format!("Invalid params for 'ci_optimize_pipeline': {e}"))?
                };
                Ok(ext
                    .ci_optimize_pipeline(req)
                    .and_then(|res| to_value_or_protocol_err(&res)))
            }
            "ui_extended_snapshot" => {
                if !raw_args.is_object() && !raw_args.is_null() {
                    return Err(
                        "Invalid params for 'ui_extended_snapshot': expected object or empty arguments"
                            .to_string(),
                    );
                }
                Ok(ext.ui_extended_snapshot())
            }
            "ui_test_source" => {
                let args: UiTestSourceArgs = serde_json::from_value(raw_args)
                    .map_err(|e| format!("Invalid params for 'ui_test_source': {e}"))?;
                Ok(ext
                    .ui_test_source(&args.test_id, &args.test_name)
                    .and_then(|res| to_value_or_protocol_err(&res)))
            }
            "ui_replay_test" => {
                let req: TestReplayRequest = serde_json::from_value(raw_args)
                    .map_err(|e| format!("Invalid params for 'ui_replay_test': {e}"))?;
                Ok(ext
                    .ui_replay_test(req)
                    .and_then(|res| to_value_or_protocol_err(&res)))
            }
            "ui_auto_measure" => {
                let req: AutoMeasureRequest = if raw_args.is_null() {
                    AutoMeasureRequest::default()
                } else {
                    serde_json::from_value(raw_args)
                        .map_err(|e| format!("Invalid params for 'ui_auto_measure': {e}"))?
                };
                Ok(ext
                    .profile_auto_measure(req)
                    .and_then(|res| to_value_or_protocol_err(&res)))
            }
            "ui_export_tests" => {
                let req: ExportProfileTestsRequest = serde_json::from_value(raw_args)
                    .map_err(|e| format!("Invalid params for 'ui_export_tests': {e}"))?;
                Ok(ext
                    .ui_export_tests(req)
                    .and_then(|res| to_value_or_protocol_err(&res)))
            }
            unknown => Err(format!("Unknown tool: {unknown}")),
        }
    }

    /// Serves line-delimited JSON-RPC 2.0 over `reader` and `writer` (MCP stdio transport),
    /// strictly bounding each input line to [`MAX_STDIO_LINE_BYTES`] (16 MiB).
    pub fn serve_stdio<R: BufRead, W: Write>(
        &self,
        mut reader: R,
        mut writer: W,
    ) -> Result<(), ForgeMcpError> {
        let mut buf = Vec::new();
        loop {
            buf.clear();
            let bytes_read = reader
                .by_ref()
                .take((MAX_STDIO_LINE_BYTES + 1) as u64)
                .read_until(b'\n', &mut buf)?;
            if bytes_read == 0 {
                break;
            }
            if buf.len() > MAX_STDIO_LINE_BYTES {
                return Err(ForgeMcpError::InvalidInput(format!(
                    "stdio JSON-RPC line exceeded {MAX_STDIO_LINE_BYTES} byte limit"
                )));
            }
            let line = std::str::from_utf8(&buf).map_err(|e| {
                ForgeMcpError::InvalidInput(format!("stdio JSON-RPC line is not valid UTF-8: {e}"))
            })?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(resp) = self.handle_jsonrpc_str(trimmed) {
                writeln!(writer, "{resp}")?;
                writer.flush()?;
            }
        }
        Ok(())
    }
}

impl<O: ForgewayOperations + 'static> McpServer<O> {
    /// Starts a stateless MCP `2026-07-28` Streamable HTTP server bound to `bind_addr`.
    ///
    /// Endpoints:
    /// - `POST /mcp` -> `200 application/json` for JSON-RPC requests/errors, `202 Accepted` for notifications
    /// - `GET /healthz` -> `200 application/json` liveness probe
    pub async fn start_http_server(
        self: Arc<Self>,
        bind_addr: SocketAddr,
    ) -> Result<McpHttpHandle, ForgeMcpError> {
        if let Some(tok) = self.bearer_token.as_deref() {
            if tok.trim().is_empty() {
                return Err(ForgeMcpError::InvalidInput(
                    "MCP HTTP server bearer_token must not be empty or whitespace".to_string(),
                ));
            }
        }
        let has_dynamic_validator =
            self.bearer_validator.is_some() || self.async_bearer_validator.is_some();
        if self.oauth_resource_metadata.is_some() && !has_dynamic_validator {
            return Err(ForgeMcpError::InvalidInput(
                "MCP HTTP server with oauth_resource_metadata requires a bearer_validator or async_bearer_validator".to_string(),
            ));
        }
        let has_static_token = self
            .bearer_token
            .as_deref()
            .is_some_and(|t| !t.trim().is_empty());
        if !has_static_token && !has_dynamic_validator {
            return Err(ForgeMcpError::InvalidInput(
                "MCP HTTP server requires a non-empty bearer_token or bearer validator; refusing unauthenticated HTTP startup".to_string(),
            ));
        }

        let listener = TcpListener::bind(bind_addr).await?;
        let local_addr = listener.local_addr()?;

        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let (conn_shutdown_tx, conn_shutdown_rx) = watch::channel(false);

        let join_handle = tokio::spawn(async move {
            let mut conn_tasks = JoinSet::new();
            let conn_semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_MCP_CONNECTIONS));

            loop {
                let permit = tokio::select! {
                    _ = &mut shutdown_rx => {
                        let _ = conn_shutdown_tx.send(true);
                        break;
                    }
                    _ = conn_tasks.join_next(), if !conn_tasks.is_empty() => {
                        continue;
                    }
                    permit_res = Arc::clone(&conn_semaphore).acquire_owned() => {
                        match permit_res {
                            Ok(p) => p,
                            Err(_) => break,
                        }
                    }
                };

                tokio::select! {
                    _ = &mut shutdown_rx => {
                        drop(permit);
                        let _ = conn_shutdown_tx.send(true);
                        break;
                    }
                    _ = conn_tasks.join_next(), if !conn_tasks.is_empty() => {
                        drop(permit);
                        continue;
                    }
                    accept_res = listener.accept() => {
                        let Ok((stream, _peer)) = accept_res else {
                            drop(permit);
                            continue;
                        };
                        let _ = stream.set_nodelay(true);
                        let io = TokioIo::new(stream);
                        let server = Arc::clone(&self);
                        let mut watch_rx = conn_shutdown_rx.clone();

                        conn_tasks.spawn(async move {
                            let _permit = permit;
                            let svc = service_fn(move |req: Request<Incoming>| {
                                let server = Arc::clone(&server);
                                async move {
                                    Ok::<_, Infallible>(
                                        handle_http_request(server, local_addr, req).await,
                                    )
                                }
                            });

                            let conn = http1::Builder::new()
                                .timer(TokioTimer::new())
                                .header_read_timeout(MCP_HEADER_READ_TIMEOUT)
                                .serve_connection(io, svc);
                            tokio::pin!(conn);

                            loop {
                                tokio::select! {
                                    res = conn.as_mut() => {
                                        let _ = res;
                                        break;
                                    }
                                    changed = watch_rx.changed() => {
                                        if changed.is_err() || *watch_rx.borrow() {
                                            conn.as_mut().graceful_shutdown();
                                            let _ = conn.as_mut().await;
                                            break;
                                        }
                                    }
                                }
                            }
                        });
                    }
                }
            }

            while conn_tasks.join_next().await.is_some() {}
        });

        Ok(McpHttpHandle {
            local_addr,
            shutdown_tx: Some(shutdown_tx),
            join_handle: Some(join_handle),
        })
    }
}

/// Handle to a running stateless MCP Streamable HTTP server.
pub struct McpHttpHandle {
    pub local_addr: SocketAddr,
    shutdown_tx: Option<oneshot::Sender<()>>,
    join_handle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for McpHttpHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpHttpHandle")
            .field("local_addr", &self.local_addr)
            .finish_non_exhaustive()
    }
}

impl McpHttpHandle {
    /// Returns the bound local socket address (useful when binding port `0`).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Gracefully stops the HTTP listener and awaits active connections.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            let _ = jh.await;
        }
    }
}

impl Drop for McpHttpHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(jh) = self.join_handle.take() {
            jh.abort();
        }
    }
}

use fw_protocol::is_same_origin_for_host;

fn is_allowed_loopback_origin(origin: &str) -> bool {
    let trimmed = origin.trim().to_ascii_lowercase();
    let Some(rest) = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
    else {
        return false;
    };
    let (host_port, trail) = rest.split_once('/').unwrap_or((rest, ""));
    if !trail.is_empty() {
        return false;
    }
    let valid_port = |p: &str| {
        !p.is_empty()
            && p.chars().all(|c| c.is_ascii_digit())
            && p.parse::<u16>().is_ok_and(|port| port > 0)
    };
    host_port == "localhost"
        || host_port.strip_prefix("localhost:").is_some_and(valid_port)
        || host_port == "127.0.0.1"
        || host_port.strip_prefix("127.0.0.1:").is_some_and(valid_port)
        || host_port == "[::1]"
        || host_port.strip_prefix("[::1]:").is_some_and(valid_port)
}

fn extract_bearer_token(auth_header: Option<&header::HeaderValue>) -> Option<&str> {
    let raw_header = auth_header.and_then(|v| v.to_str().ok())?;
    let trimmed = raw_header.trim();
    trimmed
        .strip_prefix("Bearer ")
        .or_else(|| trimmed.strip_prefix("bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn verify_mcp_bearer_auth(
    expected_token: Option<&str>,
    bearer_validator: Option<&McpBearerValidator>,
    auth_header: Option<&header::HeaderValue>,
) -> bool {
    let expected_non_empty = expected_token.map(str::trim).filter(|s| !s.is_empty());
    if expected_non_empty.is_none() && bearer_validator.is_none() {
        return false;
    }

    let Some(provided) = extract_bearer_token(auth_header) else {
        return false;
    };

    let static_ok = if let Some(expected) = expected_non_empty {
        let expected_digest = Sha256::digest(expected.as_bytes());
        let provided_digest = Sha256::digest(provided.as_bytes());

        let digest_eq = expected_digest.as_slice().ct_eq(provided_digest.as_slice());
        let len_eq = expected.len().ct_eq(&provided.len());
        bool::from(digest_eq & len_eq)
    } else {
        false
    };

    if static_ok {
        return true;
    }

    if let Some(validator) = bearer_validator {
        return validator(provided);
    }

    false
}

async fn verify_mcp_bearer_auth_async<O: ForgewayOperations>(
    server: &McpServer<O>,
    auth_header: Option<&header::HeaderValue>,
) -> bool {
    if verify_mcp_bearer_auth(
        server.bearer_token.as_deref(),
        server.bearer_validator.as_ref(),
        auth_header,
    ) {
        return true;
    }

    let Some(async_validator) = server.async_bearer_validator.as_ref() else {
        return false;
    };
    let Some(provided) = extract_bearer_token(auth_header) else {
        return false;
    };
    async_validator(provided.to_string()).await
}

fn build_www_authenticate_challenge(
    oauth_meta: Option<&OAuthProtectedResourceMetadata>,
    host_header: Option<&str>,
) -> String {
    let Some(prm) = oauth_meta else {
        return "Bearer".to_string();
    };

    let safe_host = host_header.map(str::trim).filter(|h| {
        !h.is_empty()
            && h.bytes()
                .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\\' | b'/' | b' '))
    });

    let origin = if let Some(rest) = prm.resource.strip_prefix("https://") {
        let authority = rest.split('/').next().unwrap_or("");
        if authority.ends_with(":0") {
            safe_host.map(|h| format!("https://{h}"))
        } else if !authority.is_empty() {
            Some(format!("https://{authority}"))
        } else {
            safe_host.map(|h| format!("https://{h}"))
        }
    } else if let Some(rest) = prm.resource.strip_prefix("http://") {
        let authority = rest.split('/').next().unwrap_or("");
        if authority.ends_with(":0") {
            safe_host.map(|h| format!("http://{h}"))
        } else if !authority.is_empty() {
            Some(format!("http://{authority}"))
        } else {
            safe_host.map(|h| format!("http://{h}"))
        }
    } else {
        safe_host.map(|h| format!("http://{h}"))
    };

    match origin {
        Some(orig) => {
            format!("Bearer resource_metadata=\"{orig}/.well-known/oauth-protected-resource\"")
        }
        None => "Bearer".to_string(),
    }
}

async fn handle_http_request<O: ForgewayOperations + 'static>(
    server: Arc<McpServer<O>>,
    local_addr: SocketAddr,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    let method = req.method().clone();
    let path = req.uri().path().to_owned();

    // RFC 9728 OAuth 2.0 Protected Resource Metadata discovery remains publicly readable.
    if method == Method::GET && path == "/.well-known/oauth-protected-resource" {
        return if let Some(meta) = &server.oauth_resource_metadata {
            let body = serde_json::to_vec(meta)
                .map(Bytes::from)
                .unwrap_or_else(|_| Bytes::from_static(br#"{"error":"serialization failed"}"#));
            json_http_response(StatusCode::OK, body)
        } else {
            json_http_response(
                StatusCode::NOT_FOUND,
                Bytes::from(r#"{"error":"not found"}"#),
            )
        };
    }

    // Every other HTTP route (including `POST /mcp` and `GET /healthz`) requires valid Bearer auth.
    if !verify_mcp_bearer_auth_async(&server, req.headers().get(header::AUTHORIZATION)).await {
        let payload = jsonrpc_error(
            Value::Null,
            -32000,
            "Unauthorized: missing or invalid MCP Bearer token".to_string(),
        );
        let body = Bytes::from(serialize_single_line(&payload));
        let host_hdr = req
            .headers()
            .get(header::HOST)
            .and_then(|v| v.to_str().ok());
        let www_auth =
            build_www_authenticate_challenge(server.oauth_resource_metadata.as_ref(), host_hdr);
        let www_auth_val = header::HeaderValue::from_str(&www_auth)
            .unwrap_or_else(|_| header::HeaderValue::from_static("Bearer"));
        return Response::builder()
            .status(StatusCode::UNAUTHORIZED)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::WWW_AUTHENTICATE, www_auth_val)
            .body(Full::new(body.clone()))
            .unwrap_or_else(|_| Response::new(Full::new(body)));
    }

    match (method, path.as_str()) {
        (Method::GET, "/healthz") => json_http_response(
            StatusCode::OK,
            Bytes::from(
                json!({
                    "status": "ok",
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "service": "forgeway"
                })
                .to_string(),
            ),
        ),
        (Method::POST, "/mcp") => {
            if let Some(origin_val) = req.headers().get("origin") {
                let host_header = req.headers().get("host").and_then(|v| v.to_str().ok());
                let origin_ok = origin_val.to_str().is_ok_and(|o| {
                    if local_addr.ip().is_loopback() {
                        is_allowed_loopback_origin(o)
                    } else {
                        is_same_origin_for_host(o, host_header)
                    }
                });
                if !origin_ok {
                    let payload = jsonrpc_error(
                        Value::Null,
                        -32001,
                        "Forbidden cross-origin MCP request".to_string(),
                    );
                    return json_http_response(
                        StatusCode::FORBIDDEN,
                        Bytes::from(serialize_single_line(&payload)),
                    );
                }
            }

            let collected = match http_body_util::Limited::new(req.into_body(), 16 * 1024 * 1024)
                .collect()
                .await
            {
                Ok(c) => c.to_bytes(),
                Err(err) => {
                    let payload = jsonrpc_error(
                        Value::Null,
                        JSONRPC_PARSE_ERROR,
                        format!("Failed to read HTTP request body: {err}"),
                    );
                    return json_http_response(
                        StatusCode::BAD_REQUEST,
                        Bytes::from(serialize_single_line(&payload)),
                    );
                }
            };

            let raw_str = match std::str::from_utf8(&collected) {
                Ok(s) => s.to_owned(),
                Err(err) => {
                    let payload = jsonrpc_error(
                        Value::Null,
                        JSONRPC_PARSE_ERROR,
                        format!("Invalid UTF-8 body: {err}"),
                    );
                    return json_http_response(
                        StatusCode::BAD_REQUEST,
                        Bytes::from(serialize_single_line(&payload)),
                    );
                }
            };

            let rpc_result =
                tokio::task::spawn_blocking(move || server.handle_jsonrpc_str(&raw_str))
                    .await
                    .unwrap_or_else(|join_err| {
                        let payload = jsonrpc_error(
                            Value::Null,
                            -32603,
                            format!("Internal task error: {join_err}"),
                        );
                        Some(serialize_single_line(&payload))
                    });

            match rpc_result {
                Some(resp_json) => json_http_response(StatusCode::OK, Bytes::from(resp_json)),
                None => Response::builder()
                    .status(StatusCode::ACCEPTED)
                    .body(Full::new(Bytes::new()))
                    .unwrap_or_else(|_| Response::new(Full::new(Bytes::new()))),
            }
        }
        (Method::GET | Method::DELETE, "/mcp") => Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .header(header::ALLOW, "POST")
            .body(Full::new(Bytes::new()))
            .unwrap_or_else(|_| Response::new(Full::new(Bytes::new()))),
        _ => json_http_response(
            StatusCode::NOT_FOUND,
            Bytes::from(r#"{"error":"not found"}"#),
        ),
    }
}

fn json_http_response(status: StatusCode, body: Bytes) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(body.clone()))
        .unwrap_or_else(|_| Response::new(Full::new(body)))
}

#[derive(Debug, Deserialize)]
struct ForkDestroyArgs {
    fork_id: String,
}

#[derive(Debug, Deserialize)]
struct PlanScoreArgs {
    plan_json: String,
}

#[derive(Debug, Deserialize)]
struct ReceiptVerifyArgs {
    receipt: SignedAuditReceipt,
    public_key_hex: String,
}

#[derive(Debug, Default, Deserialize)]
struct AlarmListArgs {
    #[serde(default)]
    active_only: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct AlarmAckArgs {
    alarm_id: String,
    actor: String,
}

#[derive(Debug, Default, Deserialize)]
struct ListLimitArgs {
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct PrApproveArgs {
    repo: String,
    pr_number: u64,
    commit_sha: String,
    actor: String,
    approved: bool,
}

#[derive(Debug, Deserialize)]
struct PolicyEvalArgs {
    rules_json: String,
    input_json: String,
}

#[derive(Debug, Deserialize)]
struct DriftDetectArgs {
    cloud: CloudProvider,
    inventory_json: String,
    #[serde(default)]
    tfstate_json: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CanaryEvalArgs {
    window_json: String,
}

#[derive(Debug, Deserialize)]
struct UiTestSourceArgs {
    test_id: String,
    test_name: String,
}

fn negotiate_mcp_protocol_version(params: Option<&Value>) -> &'static str {
    const SUPPORTED: &[&str] = &[
        "2024-11-05",
        "2025-03-26",
        "2025-06-18",
        "2025-11-25",
        MCP_PROTOCOL_VERSION,
    ];
    if let Some(requested) = params
        .and_then(Value::as_object)
        .and_then(|o| o.get("protocolVersion"))
        .and_then(Value::as_str)
    {
        for &ver in SUPPORTED {
            if ver == requested {
                return ver;
            }
        }
    }
    MCP_PROTOCOL_VERSION
}

fn mcp_app_resource_meta() -> Value {
    json!({
        "ui": {
            "prefersBorder": false
        },
        "com.google.antigravity/ui": {
            "scrollable": true
        }
    })
}

fn mcp_app_resource_descriptor() -> Value {
    json!({
        "uri": MCP_APP_RESOURCE_URI,
        "name": "Forgeway Verification Console",
        "description": "Interactive 3-tab Forgeway Changes, Sandboxes, and Traces verification UI for Antigravity, Claude App, and Codex.",
        "mimeType": MCP_APP_RESOURCE_MIME,
        "_meta": mcp_app_resource_meta()
    })
}

fn load_mcp_app_html() -> String {
    if let Ok(override_path) = std::env::var("FORGEWAY_APP_HTML") {
        let trimmed = override_path.trim();
        if !trimmed.is_empty() {
            if let Ok(contents) = std::fs::read_to_string(trimmed) {
                if !contents.trim().is_empty() {
                    return contents;
                }
            }
        }
    }
    MCP_APP_EMBEDDED_HTML.to_string()
}

fn handle_resources_read(id: Value, params: Option<Value>) -> Value {
    let Some(Value::Object(params_obj)) = params else {
        return jsonrpc_error(
            id,
            JSONRPC_INVALID_PARAMS,
            "Invalid params: 'resources/read' requires a params object",
        );
    };
    let Some(uri) = params_obj.get("uri").and_then(Value::as_str) else {
        return jsonrpc_error(
            id,
            JSONRPC_INVALID_PARAMS,
            "Invalid params: missing string 'uri'",
        );
    };
    if uri != MCP_APP_RESOURCE_URI {
        return jsonrpc_error(
            id,
            JSONRPC_INVALID_PARAMS,
            format!("Resource not found: {uri}"),
        );
    }
    let html = load_mcp_app_html();
    jsonrpc_ok_response(
        id,
        json!({
            "contents": [
                {
                    "uri": MCP_APP_RESOURCE_URI,
                    "mimeType": MCP_APP_RESOURCE_MIME,
                    "text": html,
                    "_meta": mcp_app_resource_meta()
                }
            ]
        }),
    )
}

fn auto_measure_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "app_name": { "type": ["string", "null"] },
            "feature_name": { "type": ["string", "null"] },
            "baseline_ref": { "type": ["string", "null"], "description": "Baseline git ref (auto-detected if omitted)" },
            "candidate_ref": { "type": ["string", "null"], "description": "Candidate git ref or WORKTREE (auto-detected if omitted)" },
            "rounds": { "type": ["integer", "null"], "minimum": 1, "maximum": 100 },
            "warmup_rounds": { "type": ["integer", "null"], "minimum": 0, "maximum": 20 },
            "concurrency": { "type": ["integer", "null"], "minimum": 1, "maximum": 64 },
            "emulate_target": { "type": ["string", "null"], "description": "Optional cloud target preset (e.g. aws-fargate-nano, aws-t4g-micro)" },
            "export_tests_dir": { "type": ["string", "null"] },
            "build_cmd": { "type": ["string", "null"] },
            "start_cmd": { "type": ["string", "null"] },
            "health_path": { "type": ["string", "null"] },
            "extra_endpoints": { "type": "array", "items": { "type": "string" } },
            "llm_endpoint": { "type": ["string", "null"] },
            "llm_provider": { "type": ["string", "null"] },
            "llm_model": { "type": ["string", "null"] },
            "llm_api_key": { "type": ["string", "null"] },
            "max_agent_turns": { "type": ["integer", "null"], "minimum": 1, "maximum": 12 }
        },
        "additionalProperties": false
    })
}

fn mcp_ui_inline_meta() -> Value {
    json!({
        "ui": {
            "resourceUri": MCP_APP_RESOURCE_URI,
            "visibility": ["model", "app"]
        }
    })
}

fn mcp_ui_pane_entrypoint_meta() -> Value {
    json!({
        "ui": {
            "resourceUri": MCP_APP_RESOURCE_URI,
            "visibility": ["model", "app"]
        },
        "com.google.antigravity/ui": {
            "entrypoints": [
                { "type": "aux_pane", "title": "Forgeway" },
                { "type": "global", "title": "Forgeway" }
            ]
        }
    })
}

fn is_sensitive_arg_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if lower.contains("api_key")
        || lower.contains("apikey")
        || lower.contains("secret")
        || lower.contains("password")
        || lower.contains("passwd")
        || lower.contains("private_key")
        || lower.contains("access_key")
        || lower.contains("authorization")
        || lower.contains("credential")
        || lower.contains("signing_seed")
        || lower.contains("bearer")
        || lower == "cookie"
        || lower == "set-cookie"
    {
        return true;
    }
    lower == "token" || lower.ends_with("_token")
}

/// Recursively redacts secret/credential fields (such as `llm_api_key`, tokens, passwords,
/// and webhook secrets) from MCP tool arguments before emitting observer / audit events.
pub fn redact_sensitive_json_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                if is_sensitive_arg_key(k) {
                    let redacted = match v {
                        Value::Null => Value::Null,
                        Value::String(s) if s.is_empty() => Value::String(String::new()),
                        Value::Number(_)
                            if !k.to_ascii_lowercase().contains("secret")
                                && !k.to_ascii_lowercase().contains("key") =>
                        {
                            v.clone()
                        }
                        _ => Value::String("[REDACTED]".to_string()),
                    };
                    out.insert(k.clone(), redacted);
                } else {
                    out.insert(k.clone(), redact_sensitive_json_value(v));
                }
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(redact_sensitive_json_value).collect()),
        other => other.clone(),
    }
}

fn to_value_or_protocol_err<T: serde::Serialize>(val: &T) -> Result<Value, ProtocolError> {
    serde_json::to_value(val).map_err(|e| ProtocolError::Serialization(e.to_string()))
}

fn jsonrpc_ok_response(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn jsonrpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into()
        }
    })
}

fn serialize_single_line(val: &Value) -> String {
    serde_json::to_string(val).unwrap_or_else(|_| {
        r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32603,"message":"Internal serialization error"}}"#
            .to_string()
    })
}

fn core_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "fork_create",
            "description": "Create an isolated copy-on-write fork from a shadow-masked golden parent.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "fork_id": { "type": "string", "description": "Unique fork identifier" },
                    "source_dir": { "type": "string", "description": "Golden parent directory path" },
                    "target_root": { "type": "string", "description": "Root directory under which the fork is created" },
                    "backend": {
                        "type": "string",
                        "enum": ["auto", "btrfs", "zfs", "apfs", "xfs_reflink", "copy"],
                        "description": "Preferred CoW storage backend"
                    },
                    "mask_pii": { "type": "boolean", "description": "Scrub PII and secrets deterministically" },
                    "mask_salt": { "type": "string", "description": "HMAC salt used for deterministic masking" },
                    "virtual_time_offset_sec": { "type": "integer", "description": "Virtual clock offset in seconds" },
                    "db_port": { "type": ["integer", "null"], "description": "Optional isolated Postgres port" },
                    "egress_stub_endpoint": { "type": ["string", "null"], "description": "Optional sealed egress replay stub endpoint" }
                },
                "required": [
                    "fork_id",
                    "source_dir",
                    "target_root",
                    "backend",
                    "mask_pii",
                    "mask_salt",
                    "virtual_time_offset_sec"
                ],
                "additionalProperties": false
            },
            "_meta": mcp_ui_inline_meta()
        }),
        json!({
            "name": "fork_list",
            "description": "List all active Forgeway CoW forks tracked in the local state store.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            },
            "_meta": mcp_ui_inline_meta()
        }),
        json!({
            "name": "fork_destroy",
            "description": "Destroy an isolated CoW fork and remove it from the local state store.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "fork_id": { "type": "string", "description": "Identifier of the fork to destroy" }
                },
                "required": ["fork_id"],
                "additionalProperties": false
            },
            "_meta": {
                "ui": {
                    "visibility": ["model", "app"]
                }
            }
        }),
        json!({
            "name": "plan_score",
            "description": "Score a Terraform/OpenTofu/Pulumi JSON plan for blast radius, destructive actions, and IAM/network sensitivity.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "plan_json": { "type": "string", "description": "Raw JSON plan output string" }
                },
                "required": ["plan_json"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "prove_evaluate",
            "description": "Evaluate a full ProofBundleInput against the asymmetric risk gate, emit a signed DSSE audit receipt, and render the PR proof comment.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo": { "type": "string" },
                    "pr_number": { "type": ["integer", "null"] },
                    "base_commit": { "type": "string" },
                    "candidate_commit": { "type": "string" },
                    "change_category": { "type": ["string", "null"] },
                    "environment": { "type": ["string", "null"] },
                    "triggering_actor": { "type": "string" },
                    "approving_actor": { "type": ["string", "null"] },
                    "tri_fork": { "type": ["object", "null"] },
                    "browser": { "type": ["object", "null"] },
                    "iac": { "type": ["object", "null"] },
                    "sql_lint": { "type": ["object", "null"] },
                    "external_signals": {
                        "type": "array",
                        "items": { "type": "object" }
                    }
                },
                "required": [
                    "repo",
                    "base_commit",
                    "candidate_commit",
                    "triggering_actor"
                ],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "receipt_verify",
            "description": "Verify the Ed25519 DSSE signature and statement digest of a SignedAuditReceipt.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "receipt": {
                        "type": "object",
                        "description": "SignedAuditReceipt JSON object"
                    },
                    "public_key_hex": {
                        "type": "string",
                        "description": "Hex-encoded 32-byte Ed25519 public key"
                    }
                },
                "required": ["receipt", "public_key_hex"],
                "additionalProperties": false
            }
        }),
    ]
}

fn platform_extension_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "status_snapshot",
            "description": "Return a live Forgeway DashboardSnapshot across forks, proof runs, incidents, receipts, and queued jobs.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            },
            "_meta": mcp_ui_inline_meta()
        }),
        json!({
            "name": "alarm_list",
            "description": "List active or all persisted Forgeway SLO alarms.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "active_only": { "type": "boolean", "description": "When true, return only firing/acknowledged alarms" }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "alarm_ack",
            "description": "Acknowledge a firing Forgeway SLO alarm on behalf of an operator handle.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "alarm_id": { "type": "string", "description": "Identifier of the firing alarm" },
                    "actor": { "type": "string", "description": "Operator handle acknowledging the alarm" }
                },
                "required": ["alarm_id", "actor"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "incident_list",
            "description": "List recent Forgeway production incident reproductions and proven fixes.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1, "maximum": 1000 }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "changelog_list",
            "description": "List recent Ed25519-signed Forgeway Change Log entries.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": { "type": "integer", "minimum": 1, "maximum": 1000 }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "pr_approve",
            "description": "Record a distinct human approval or rejection for a PR commit.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "repo": { "type": "string" },
                    "pr_number": { "type": "integer" },
                    "commit_sha": { "type": "string" },
                    "actor": { "type": "string" },
                    "approved": { "type": "boolean" }
                },
                "required": ["repo", "pr_number", "commit_sha", "actor", "approved"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "stack_audit",
            "description": "Return and license/digest-audit the OCI-pinned Forgeway Stack Catalogue.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }),
        json!({
            "name": "policy_eval",
            "description": "Evaluate declarative CEL-subset policy rules against a JSON input document.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "rules_json": { "type": "string", "description": "JSON array of PolicyRule definitions" },
                    "input_json": { "type": "string", "description": "JSON document evaluated against CEL policies" }
                },
                "required": ["rules_json", "input_json"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "drift_detect",
            "description": "Detect brownfield AWS/GCP/Azure cloud drift against OpenTofu state and synthesize 0-diff import HCL.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "cloud": { "type": "string", "enum": ["aws", "gcp", "azure"] },
                    "inventory_json": { "type": "string", "description": "Cloud inventory JSON snapshot" },
                    "tfstate_json": { "type": ["string", "null"], "description": "Optional OpenTofu/Terraform v4 state JSON" }
                },
                "required": ["cloud", "inventory_json"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "canary_eval",
            "description": "Evaluate a progressive CanaryTelemetryWindow into Promote, Hold, or Rollback.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "window_json": { "type": "string", "description": "CanaryTelemetryWindow JSON payload" }
                },
                "required": ["window_json"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "profile_auto_measure",
            "description": "Explore repository git diff, discover HTTP routes and impacted tests (plus optional sandboxed BYOK LLM benchmark synthesis), and run ephemeral dual-fork A/B performance & capacity profiling.",
            "inputSchema": auto_measure_input_schema(),
            "_meta": mcp_ui_inline_meta()
        }),
        json!({
            "name": "ci_optimize_pipeline",
            "description": "Analyze repository CI pipeline critical path, caching, duplicate builds, and runner hardware sizing; synthesize a faster parallel/cached workflow without dropping tests; and optionally verify speedup across Dual CoW Forks.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workflow_path": { "type": ["string", "null"], "description": "Workspace-relative workflow path (e.g. .github/workflows/ci.yml); auto-detected if omitted" },
                    "verify_in_forks": { "type": "boolean", "description": "Execute baseline vs optimized pipeline steps empirically across isolated CoW forks" },
                    "apply_mode": { "type": ["string", "null"], "enum": ["preview", "write_file", "create_branch", null] },
                    "target_branch": { "type": ["string", "null"], "description": "Safe forgeway/*, fix/*, or feat/* branch when apply_mode=create_branch" },
                    "output_path": { "type": ["string", "null"] }
                },
                "additionalProperties": false
            }
        }),
    ]
}

fn verification_oracle_extra_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "compare_branch",
            "description": "Unified Split-Plane branch verification: forks base vs. head, runs sandboxed tests, SQL/Postgres lock proof, optional replay & browser diff, A/B latency/RSS/trace profiling, and returns one verdict, Why-This-PR-Failed report, and Ed25519 DSSE receipt.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "app_name": { "type": ["string", "null"] },
                    "feature_name": { "type": ["string", "null"] },
                    "baseline_ref": { "type": ["string", "null"], "description": "Baseline git ref (defaults to main or HEAD~1)" },
                    "candidate_ref": { "type": ["string", "null"], "description": "Candidate git ref or WORKTREE" },
                    "rounds": { "type": ["integer", "null"], "minimum": 1, "maximum": 50 },
                    "warmup_rounds": { "type": ["integer", "null"], "minimum": 0, "maximum": 10 },
                    "concurrency": { "type": ["integer", "null"], "minimum": 1, "maximum": 32 },
                    "emulate_target": { "type": ["string", "null"] },
                    "build_cmd": { "type": ["string", "null"] },
                    "start_cmd": { "type": ["string", "null"] },
                    "health_path": { "type": ["string", "null"] },
                    "extra_endpoints": { "type": "array", "items": { "type": "string" } },
                    "migrations_dir": { "type": ["string", "null"] },
                    "live_db": { "type": ["string", "null"], "description": "SQLite file path or postgres:// URI for live pg_locks proof" },
                    "workload_queries": { "type": "array", "items": { "type": "string" } },
                    "corpus_path": { "type": ["string", "null"] },
                    "base_a_url": { "type": ["string", "null"] },
                    "base_b_url": { "type": ["string", "null"] },
                    "candidate_url": { "type": ["string", "null"] },
                    "browser_base_url": { "type": ["string", "null"] },
                    "browser_candidate_url": { "type": ["string", "null"] },
                    "browser_routes": { "type": "array", "items": { "type": "string" } },
                    "base_a_db": { "type": ["string", "null"], "description": "Optional SQLite path or postgres:// URI for Base-A post-state DB diff" },
                    "base_b_db": { "type": ["string", "null"], "description": "Optional SQLite path or postgres:// URI for Base-B noise-masking oracle" },
                    "candidate_db": { "type": ["string", "null"], "description": "Optional SQLite path or postgres:// URI for Candidate post-state DB diff & SQL [[invariants]]" },
                    "openapi_path": { "type": ["string", "null"], "description": "Workspace-relative OpenAPI 3.0/3.1 JSON path for property exploration" },
                    "explore_properties": { "type": ["boolean", "null"], "description": "Run choice-sequence API property exploration & counterexample shrinking" },
                    "explore_cases": { "type": ["integer", "null"], "minimum": 1, "maximum": 200 },
                    "prove_races": { "type": ["boolean", "null"], "description": "Run barrier-synchronized concurrency race & isolation anomaly proving" },
                    "mutate_diff": { "type": ["boolean", "null"], "description": "Run parallel CoW diff-scoped mutation testing on modified lines" },
                    "max_mutants": { "type": ["integer", "null"], "minimum": 1, "maximum": 64 },
                    "browser_boundary_fuzz": { "type": ["boolean", "null"], "description": "Probe frontend routes with null/empty/zero/Unicode boundary JSON payloads in Chrome" }
                },
                "additionalProperties": false
            },
            "_meta": mcp_ui_inline_meta()
        }),
        json!({
            "name": "sql_prove",
            "description": "Lint SQL migrations for dangerous table locks and optionally execute live SQLite or PostgreSQL (pg_locks / EXPLAIN) migration lock proving under concurrent probe queries.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "migrations_dir": { "type": "string", "description": "Workspace-relative path to SQL migrations directory or file" },
                    "live_db": { "type": ["string", "null"], "description": "Optional SQLite path or postgres:// / postgresql:// DSN" },
                    "workload_queries": { "type": "array", "items": { "type": "string" } },
                    "max_allowed_lock_ms": { "type": ["integer", "null"], "minimum": 1 }
                },
                "required": ["migrations_dir"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "replay_traffic",
            "description": "Run a deterministic Tri-Fork (base-a, base-b, candidate) differential HTTP replay proof filtering baseline jitter.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "corpus_path": { "type": "string" },
                    "base_a": { "type": "string" },
                    "base_b": { "type": "string" },
                    "candidate": { "type": "string" }
                },
                "required": ["corpus_path", "base_a", "base_b", "candidate"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "browser_prove",
            "description": "Run deterministic headless Chrome screenshot and DOM diff verification between base and candidate URLs.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "base_url": { "type": "string" },
                    "candidate_url": { "type": "string" },
                    "routes": { "type": "array", "items": { "type": "string" } },
                    "epoch_ms": { "type": ["integer", "null"] }
                },
                "required": ["base_url", "candidate_url"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "inspect_trace",
            "description": "Return recent branch comparison profiles (with failure_reasons and metrics), L7/SQL/CPU trace waterfalls, and active CoW sandboxes.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": { "type": ["integer", "null"], "minimum": 1, "maximum": 50 },
                    "profile_id": { "type": ["string", "null"] }
                },
                "additionalProperties": false
            },
            "_meta": mcp_ui_pane_entrypoint_meta()
        }),
        json!({
            "name": "verify_properties",
            "description": "Run stateful choice-sequence API property exploration (read purity, idempotence, pagination partition, 5xx freedom, shrunk minimal counterexamples), post-state DB equivalence diffing, declarative [[invariants]], and concurrency race proving.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target_url": { "type": ["string", "null"], "description": "Candidate HTTP base URL to explore" },
                    "baseline_url": { "type": ["string", "null"], "description": "Optional baseline HTTP base URL for differential refinement" },
                    "openapi_path": { "type": ["string", "null"], "description": "Optional workspace-relative OpenAPI 3.0/3.1 JSON path" },
                    "routes": { "type": "array", "items": { "type": "string" }, "description": "Routes to explore ('GET /api/items', 'POST /api/claim')" },
                    "base_a_db": { "type": ["string", "null"], "description": "Optional Base-A SQLite path or postgres:// URI" },
                    "base_b_db": { "type": ["string", "null"], "description": "Optional Base-B SQLite path or postgres:// URI" },
                    "candidate_db": { "type": ["string", "null"], "description": "Optional Candidate SQLite path or postgres:// URI" },
                    "explore_cases": { "type": ["integer", "null"], "minimum": 1, "maximum": 200 },
                    "prove_races": { "type": ["boolean", "null"] },
                    "race_concurrency": { "type": ["integer", "null"], "minimum": 2, "maximum": 32 },
                    "seed": { "type": ["integer", "null"] }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "verify_diff_mutations",
            "description": "Run parallel Copy-on-Write diff-scoped mutation testing strictly on git-diff-touched lines inside network-denied OS sandboxes and report any surviving mutants.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "baseline_ref": { "type": ["string", "null"], "description": "Baseline git ref (defaults to main or HEAD~1)" },
                    "candidate_ref": { "type": ["string", "null"], "description": "Candidate git ref or WORKTREE" },
                    "max_mutants": { "type": ["integer", "null"], "minimum": 1, "maximum": 64 },
                    "min_mutation_score_pct": { "type": ["number", "null"], "minimum": 0.0, "maximum": 100.0 },
                    "test_cmd": { "type": ["string", "null"], "description": "Optional custom test command override" }
                },
                "additionalProperties": false
            }
        }),
    ]
}

fn ui_app_only_tool_definitions() -> Vec<Value> {
    let app_only = json!({
        "ui": {
            "visibility": ["app"]
        }
    });
    vec![
        json!({
            "name": "ui_extended_snapshot",
            "description": "App-only snapshot hydration endpoint returning ConsoleExtendedSnapshot and workspace_root.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            },
            "_meta": app_only
        }),
        json!({
            "name": "ui_test_source",
            "description": "App-only workspace test source code inspector.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "test_id": { "type": "string" },
                    "test_name": { "type": "string" }
                },
                "required": ["test_id", "test_name"],
                "additionalProperties": false
            },
            "_meta": app_only
        }),
        json!({
            "name": "ui_replay_test",
            "description": "App-only single-test CoW sandbox replay runner.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "test_id": { "type": "string" },
                    "test_name": { "type": "string" },
                    "fork_id": { "type": ["string", "null"] },
                    "session_id": { "type": ["string", "null"] }
                },
                "required": ["test_id", "test_name"],
                "additionalProperties": false
            },
            "_meta": app_only
        }),
        json!({
            "name": "ui_auto_measure",
            "description": "App-only dual-fork A/B auto-measure trigger.",
            "inputSchema": auto_measure_input_schema(),
            "_meta": app_only
        }),
        json!({
            "name": "ui_export_tests",
            "description": "App-only verified test exporter.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "profile_id": { "type": "string" },
                    "target_dir": { "type": ["string", "null"] }
                },
                "required": ["profile_id"],
                "additionalProperties": false
            },
            "_meta": app_only
        }),
    ]
}

fn tool_definitions_for_profile_with_options(
    profile: McpToolProfile,
    include_ui_app_tools: bool,
) -> Value {
    let mut tools = match profile {
        McpToolProfile::CoreOnly => core_tool_definitions(),
        McpToolProfile::VerificationOracle => {
            let core = core_tool_definitions();
            let mut tools = Vec::with_capacity(12);
            for name in ["fork_create", "fork_list", "fork_destroy"] {
                if let Some(def) = core.iter().find(|t| t["name"] == name) {
                    tools.push(def.clone());
                }
            }
            tools.extend(verification_oracle_extra_tool_definitions());
            if let Some(def) = core.iter().find(|t| t["name"] == "receipt_verify") {
                tools.push(def.clone());
            }
            let platform = platform_extension_tool_definitions();
            if let Some(def) = platform.iter().find(|t| t["name"] == "status_snapshot") {
                tools.push(def.clone());
            }
            tools
        }
        McpToolProfile::FullPlatform => {
            let mut tools = core_tool_definitions();
            tools.extend(platform_extension_tool_definitions());
            tools.extend(verification_oracle_extra_tool_definitions());
            tools
        }
    };
    if include_ui_app_tools {
        tools.extend(ui_app_only_tool_definitions());
    }
    Value::Array(tools)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_mcp_bearer_auth_fails_closed_when_unconfigured_or_blank() {
        let hdr = header::HeaderValue::from_static("Bearer some-token");
        assert!(!verify_mcp_bearer_auth(None, None, None));
        assert!(!verify_mcp_bearer_auth(None, None, Some(&hdr)));
        assert!(!verify_mcp_bearer_auth(Some("   "), None, Some(&hdr)));
        assert!(verify_mcp_bearer_auth(Some("some-token"), None, Some(&hdr)));
    }

    #[test]
    fn redact_sensitive_json_value_scrubs_llm_api_key_and_tokens() {
        let raw = json!({
            "app_name": "checkout",
            "llm_api_key": "sk-secret-key-12345",
            "nested": {
                "auth_token": "ghp_super_secret",
                "prompt_tokens": 128,
                "webhook_secret": "whsec_999",
                "safe": "ok"
            }
        });
        let redacted = redact_sensitive_json_value(&raw);
        let serialized = serde_json::to_string(&redacted).unwrap();
        assert!(!serialized.contains("sk-secret-key-12345"));
        assert!(!serialized.contains("ghp_super_secret"));
        assert!(!serialized.contains("whsec_999"));
        assert_eq!(redacted["llm_api_key"], "[REDACTED]");
        assert_eq!(redacted["nested"]["auth_token"], "[REDACTED]");
        assert_eq!(redacted["nested"]["prompt_tokens"], 128);
        assert_eq!(redacted["nested"]["safe"], "ok");
    }
}
