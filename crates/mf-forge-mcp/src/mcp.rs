//! Stateless `2026-07-28` Model Context Protocol (MCP) server over JSON-RPC 2.0
//! (line-delimited stdio and Streamable HTTP without stateful session IDs).

use std::convert::Infallible;
use std::io::{BufRead, Write};
use std::net::SocketAddr;
use std::sync::Arc;

use bytes::Bytes;
use http::{header, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_protocol::{
    ForkSpec, MakefastOperations, ProofBundleInput, ProtocolError, SignedAuditReceipt,
};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};

use crate::error::ForgeMcpError;

/// Supported stateless Model Context Protocol revision.
pub const MCP_PROTOCOL_VERSION: &str = "2026-07-28";

const JSONRPC_PARSE_ERROR: i64 = -32700;
const JSONRPC_INVALID_REQUEST: i64 = -32600;
const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
const JSONRPC_INVALID_PARAMS: i64 = -32602;

/// Stateless `2026-07-28` MCP server dispatching typed tool invocations to `O`.
pub struct McpServer<O: MakefastOperations> {
    ops: Arc<O>,
}

impl<O: MakefastOperations> std::fmt::Debug for McpServer<O> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpServer").finish_non_exhaustive()
    }
}

impl<O: MakefastOperations> McpServer<O> {
    /// Creates a new stateless MCP server backed by `ops`.
    pub fn new(ops: Arc<O>) -> Self {
        Self { ops }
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
            "initialize" => Some(jsonrpc_ok_response(
                id,
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {
                        "tools": {
                            "listChanged": false
                        }
                    },
                    "serverInfo": {
                        "name": "makefast",
                        "version": "0.1.0"
                    }
                }),
            )),
            "ping" => Some(jsonrpc_ok_response(id, json!({}))),
            "tools/list" => Some(jsonrpc_ok_response(
                id,
                json!({
                    "tools": tool_definitions()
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

        match self.dispatch_tool(&tool_name, raw_args) {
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
                let args: PlanScoreArgs = serde_json::from_value(raw_args)
                    .map_err(|e| format!("Invalid params for 'plan_score': {e}"))?;
                Ok(self
                    .ops
                    .plan_score(&args.plan_json)
                    .and_then(|report| to_value_or_protocol_err(&report)))
            }
            "prove_evaluate" => {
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
            other => Err(format!("Unknown tool: {other}")),
        }
    }

    /// Serves line-delimited JSON-RPC 2.0 over `reader` and `writer` (MCP stdio transport).
    pub fn serve_stdio<R: BufRead, W: Write>(
        &self,
        mut reader: R,
        mut writer: W,
    ) -> Result<(), ForgeMcpError> {
        let mut line = String::new();
        loop {
            line.clear();
            let bytes_read = reader.read_line(&mut line)?;
            if bytes_read == 0 {
                break;
            }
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

impl<O: MakefastOperations + 'static> McpServer<O> {
    /// Starts a stateless MCP `2026-07-28` Streamable HTTP server bound to `bind_addr`.
    ///
    /// Endpoints:
    /// - `POST /mcp` -> `200 application/json` for JSON-RPC requests/errors, `202 Accepted` for notifications
    /// - `GET /healthz` -> `200 application/json` liveness probe
    pub async fn start_http_server(
        self: Arc<Self>,
        bind_addr: SocketAddr,
    ) -> Result<McpHttpHandle, ForgeMcpError> {
        let listener = TcpListener::bind(bind_addr).await?;
        let local_addr = listener.local_addr()?;

        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let (conn_shutdown_tx, conn_shutdown_rx) = watch::channel(false);

        let join_handle = tokio::spawn(async move {
            let mut conn_tasks = JoinSet::new();

            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => {
                        let _ = conn_shutdown_tx.send(true);
                        break;
                    }
                    accept_res = listener.accept() => {
                        let Ok((stream, _peer)) = accept_res else {
                            continue;
                        };
                        let _ = stream.set_nodelay(true);
                        let io = TokioIo::new(stream);
                        let server = Arc::clone(&self);
                        let mut watch_rx = conn_shutdown_rx.clone();

                        conn_tasks.spawn(async move {
                            let svc = service_fn(move |req: Request<Incoming>| {
                                let server = Arc::clone(&server);
                                async move {
                                    Ok::<_, Infallible>(handle_http_request(server, req).await)
                                }
                            });

                            let conn = http1::Builder::new().serve_connection(io, svc);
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

fn is_allowed_loopback_origin(origin: &str) -> bool {
    let trimmed = origin.trim().to_ascii_lowercase();
    let Some(rest) = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
    else {
        return false;
    };
    let host_port = rest.split('/').next().unwrap_or("");
    host_port == "localhost"
        || host_port.starts_with("localhost:")
        || host_port == "127.0.0.1"
        || host_port.starts_with("127.0.0.1:")
        || host_port == "[::1]"
        || host_port.starts_with("[::1]:")
}

async fn handle_http_request<O: MakefastOperations + 'static>(
    server: Arc<McpServer<O>>,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    let method = req.method().clone();
    let path = req.uri().path().to_owned();

    match (method, path.as_str()) {
        (Method::GET, "/healthz") => json_http_response(
            StatusCode::OK,
            Bytes::from(
                json!({
                    "status": "ok",
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "service": "makefast"
                })
                .to_string(),
            ),
        ),
        (Method::POST, "/mcp") => {
            if let Some(origin_val) = req.headers().get("origin") {
                let origin_ok = origin_val.to_str().is_ok_and(is_allowed_loopback_origin);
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

fn tool_definitions() -> Value {
    json!([
        {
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
            }
        },
        {
            "name": "fork_list",
            "description": "List all active Makefast CoW forks tracked in the local state store.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "fork_destroy",
            "description": "Destroy an isolated CoW fork and remove it from the local state store.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "fork_id": { "type": "string", "description": "Identifier of the fork to destroy" }
                },
                "required": ["fork_id"],
                "additionalProperties": false
            }
        },
        {
            "name": "plan_score",
            "description": "Score a Terraform/OpenTofu/Pulumi JSON plan for blast radius, destructive actions, and monthly USD delta.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "plan_json": { "type": "string", "description": "Raw JSON plan output string" }
                },
                "required": ["plan_json"],
                "additionalProperties": false
            }
        },
        {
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
        },
        {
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
        }
    ])
}
