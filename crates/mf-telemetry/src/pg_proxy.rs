//! Zero-config PostgreSQL v3 wire proxy for live SQL span capture.
//!
//! Interposes between a local/fork service and PostgreSQL on loopback, transparently
//! forwarding PostgreSQL Frontend/Backend v3 frames while measuring exact per-query
//! execution latency, extracting SQL statements (`Query 'Q'` and Extended `Parse 'P'`
//! and `Execute 'E'`), correlating to active W3C `traceparent` contexts (either via an
//! inline SQL comment `/*traceparent=00-<tid>-<sid>-01*/` or the shared active request
//! trace context), and persisting real `SQL` [`SpanRecord`]s into [`TelemetryStore`].

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, Notify};
use tokio::task::JoinHandle;

use crate::{SpanRecord, TelemetryError, TelemetryStore};

/// Shared active request trace context so zero-config SQL queries captured on the wire
/// automatically nest under the currently executing HTTP probe span even when the app
/// does not inject SQL `/*traceparent=...*/` comments.
#[derive(Debug, Default)]
pub struct ActiveTraceContext {
    inner: Mutex<Option<(String, String)>>,
}

impl ActiveTraceContext {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&self, trace_id: String, parent_span_id: String) {
        if let Ok(mut guard) = self.inner.lock() {
            *guard = Some((trace_id, parent_span_id));
        }
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            *guard = None;
        }
    }

    pub fn current(&self) -> Option<(String, String)> {
        self.inner.lock().ok().and_then(|g| g.clone())
    }
}

/// Recorded PostgreSQL v3 wire query event with connection identity for concurrency race
/// and Adya transaction dependency graph reconstruction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgWireSqlEvent {
    pub connection_id: u64,
    pub seq: u64,
    pub sql: String,
    pub operation: String,
    pub is_write: bool,
    pub is_error: bool,
    pub start_epoch_ms: i64,
    pub end_epoch_ms: i64,
}

#[derive(Debug, Default)]
struct SelectBeforeWriteBarrierState {
    party_size: usize,
    timeout_ms: u64,
    generation: u64,
    arrived_connections: BTreeSet<u64>,
}

/// Optional PCT / barrier scheduler holding concurrent PostgreSQL connections right before
/// their mutating `UPDATE`/`INSERT`/`DELETE` statement until `party_size` connections have
/// completed their preceding `SELECT`s (bounded by `timeout_ms` so non-contending flows never hang).
#[derive(Debug, Default)]
pub struct PgSelectWriteBarrier {
    state: Mutex<SelectBeforeWriteBarrierState>,
    notify: Notify,
}

impl PgSelectWriteBarrier {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn enable(&self, party_size: usize, timeout_ms: u64) {
        if let Ok(mut st) = self.state.lock() {
            st.party_size = party_size;
            st.timeout_ms = timeout_ms.clamp(10, 5_000);
            st.generation = st.generation.wrapping_add(1);
            st.arrived_connections.clear();
        }
        self.notify.notify_waiters();
    }

    pub fn disable(&self) {
        if let Ok(mut st) = self.state.lock() {
            st.party_size = 0;
            st.arrived_connections.clear();
            st.generation = st.generation.wrapping_add(1);
        }
        self.notify.notify_waiters();
    }

    async fn wait_before_write(&self, conn_id: u64) {
        let (target_gen, timeout_dur) = {
            let Ok(mut st) = self.state.lock() else {
                return;
            };
            if st.party_size < 2 {
                return;
            }
            st.arrived_connections.insert(conn_id);
            if st.arrived_connections.len() >= st.party_size {
                st.arrived_connections.clear();
                st.generation = st.generation.wrapping_add(1);
                drop(st);
                self.notify.notify_waiters();
                return;
            }
            (st.generation, Duration::from_millis(st.timeout_ms))
        };

        let deadline = tokio::time::Instant::now() + timeout_dur;
        loop {
            let notified = self.notify.notified();
            {
                if let Ok(st) = self.state.lock() {
                    if st.party_size < 2 || st.generation != target_gen {
                        return;
                    }
                }
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                if let Ok(mut st) = self.state.lock() {
                    if st.generation == target_gen {
                        st.arrived_connections.clear();
                        st.generation = st.generation.wrapping_add(1);
                    }
                }
                self.notify.notify_waiters();
                return;
            }
        }
    }
}

fn is_mutating_sql(sql: &str) -> bool {
    let trimmed = sql.trim();
    let without_comment = if let Some(rest) = trimmed.strip_prefix("/*") {
        rest.split_once("*/")
            .map(|(_, after)| after.trim())
            .unwrap_or(trimmed)
    } else {
        trimmed
    };
    let verb = without_comment
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_uppercase();
    matches!(verb.as_str(), "UPDATE" | "INSERT" | "DELETE")
}

/// Handle to a running loopback PostgreSQL v3 wire-capture proxy.
pub struct PgWireProxyHandle {
    addr: SocketAddr,
    query_count: Arc<AtomicU64>,
    error_count: Arc<AtomicU64>,
    trace_ctx: Arc<ActiveTraceContext>,
    race_barrier: Arc<PgSelectWriteBarrier>,
    wire_events: Arc<Mutex<Vec<PgWireSqlEvent>>>,
    shutdown_tx: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl PgWireProxyHandle {
    /// Starts a transparent PostgreSQL v3 TCP proxy forwarding to `upstream_addr` and
    /// emitting real `db.system = "postgresql"` spans into `store`.
    pub async fn start(
        upstream_addr: SocketAddr,
        service_name: impl Into<String>,
        workload_label: Option<String>,
        store: Arc<TelemetryStore>,
        trace_ctx: Option<Arc<ActiveTraceContext>>,
    ) -> Result<Self, TelemetryError> {
        let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await?;
        let addr = listener.local_addr()?;
        let query_count = Arc::new(AtomicU64::new(0));
        let error_count = Arc::new(AtomicU64::new(0));
        let trace_ctx = trace_ctx.unwrap_or_else(|| Arc::new(ActiveTraceContext::new()));
        let race_barrier = Arc::new(PgSelectWriteBarrier::new());
        let wire_events: Arc<Mutex<Vec<PgWireSqlEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let next_conn_id = Arc::new(AtomicU64::new(1));
        let service_name = Arc::new(service_name.into());
        let workload_label = Arc::new(workload_label);

        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let q_count_bg = Arc::clone(&query_count);
        let e_count_bg = Arc::clone(&error_count);
        let ctx_bg = Arc::clone(&trace_ctx);
        let bar_bg = Arc::clone(&race_barrier);
        let ev_bg = Arc::clone(&wire_events);

        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    accept_res = listener.accept() => {
                        let Ok((client_stream, _)) = accept_res else {
                            continue;
                        };
                        let conn_id = next_conn_id.fetch_add(1, Ordering::Relaxed);
                        let svc = Arc::clone(&service_name);
                        let wl = Arc::clone(&workload_label);
                        let st = Arc::clone(&store);
                        let qc = Arc::clone(&q_count_bg);
                        let ec = Arc::clone(&e_count_bg);
                        let ctx = Arc::clone(&ctx_bg);
                        let bar = Arc::clone(&bar_bg);
                        let evs = Arc::clone(&ev_bg);
                        tokio::spawn(async move {
                            let _ = proxy_pg_connection(
                                conn_id,
                                client_stream,
                                upstream_addr,
                                svc,
                                wl,
                                st,
                                qc,
                                ec,
                                ctx,
                                bar,
                                evs,
                            )
                            .await;
                        });
                    }
                }
            }
        });

        Ok(Self {
            addr,
            query_count,
            error_count,
            trace_ctx,
            race_barrier,
            wire_events,
            shutdown_tx: Some(shutdown_tx),
            task: Some(task),
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    pub fn query_count(&self) -> u64 {
        self.query_count.load(Ordering::Relaxed)
    }

    pub fn error_count(&self) -> u64 {
        self.error_count.load(Ordering::Relaxed)
    }

    pub fn trace_context(&self) -> Arc<ActiveTraceContext> {
        Arc::clone(&self.trace_ctx)
    }

    /// Enables Plane 1 barrier synchronization holding concurrent PostgreSQL connections before
    /// their mutating `UPDATE`/`INSERT`/`DELETE` statement until `party_size` connections arrive
    /// (bounded by `timeout_ms` so non-contending queries never deadlock).
    pub fn enable_select_before_write_barrier(&self, party_size: usize, timeout_ms: u64) {
        self.race_barrier.enable(party_size, timeout_ms);
    }

    pub fn disable_select_before_write_barrier(&self) {
        self.race_barrier.disable();
    }

    pub fn recorded_sql_events(&self) -> Vec<PgWireSqlEvent> {
        self.wire_events
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn clear_recorded_sql_events(&self) {
        if let Ok(mut g) = self.wire_events.lock() {
            g.clear();
        }
    }

    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.task.take() {
            let _ = tokio::time::timeout(std::time::Duration::from_millis(500), task).await;
        }
    }
}

impl Drop for PgWireProxyHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

#[derive(Debug)]
struct PendingQuery {
    seq: u64,
    sql: String,
    is_write: bool,
    started_at: Instant,
    start_epoch_ms: i64,
    trace_id: String,
    parent_span_id: Option<String>,
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn parse_traceparent_comment(sql: &str) -> Option<(String, String)> {
    let marker = "traceparent=";
    let idx = sql.find(marker)?;
    let rest = &sql[idx + marker.len()..];
    let token: String = rest
        .chars()
        .take_while(|c| c.is_ascii_hexdigit() || *c == '-')
        .collect();
    let mut parts = token.split('-');
    let _ver = parts.next()?;
    let tid = parts.next()?;
    let sid = parts.next()?;
    if tid.len() == 32 && sid.len() == 16 {
        Some((tid.to_ascii_lowercase(), sid.to_ascii_lowercase()))
    } else {
        None
    }
}

fn extract_sql_operation(sql: &str) -> String {
    let trimmed = sql.trim();
    // Skip leading /* ... */ comments when deriving operation label.
    let without_comment = if let Some(rest) = trimmed.strip_prefix("/*") {
        rest.split_once("*/")
            .map(|(_, after)| after.trim())
            .unwrap_or(trimmed)
    } else {
        trimmed
    };
    let verb = without_comment
        .split_whitespace()
        .next()
        .unwrap_or("SQL")
        .to_ascii_uppercase();
    // Try to include primary table name for readable span names (e.g. "SELECT listings").
    let words: Vec<&str> = without_comment.split_whitespace().collect();
    for (i, w) in words.iter().enumerate() {
        let up = w.to_ascii_uppercase();
        if matches!(up.as_str(), "FROM" | "INTO" | "UPDATE" | "JOIN") {
            if let Some(tbl) = words.get(i + 1) {
                let clean_tbl =
                    tbl.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '.');
                if !clean_tbl.is_empty() {
                    return format!("{verb} {clean_tbl}");
                }
            }
        }
    }
    verb
}

static NEXT_SPAN_NONCE: AtomicU64 = AtomicU64::new(1);

fn random_hex_id(bytes: usize, seq: u64) -> String {
    use sha2::{Digest, Sha256};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let nonce = NEXT_SPAN_NONCE.fetch_add(1, Ordering::Relaxed);
    let mut h = Sha256::new();
    h.update(nanos.to_le_bytes());
    h.update(seq.to_le_bytes());
    h.update(nonce.to_le_bytes());
    let digest = h.finalize();
    let hex = hex::encode(digest);
    hex.chars().take(bytes * 2).collect()
}

fn epoch_ms_to_rfc3339(epoch_ms: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(epoch_ms)
        .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_else(|| chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

#[allow(clippy::too_many_arguments)]
async fn proxy_pg_connection(
    conn_id: u64,
    mut client: TcpStream,
    upstream_addr: SocketAddr,
    service_name: Arc<String>,
    workload_label: Arc<Option<String>>,
    store: Arc<TelemetryStore>,
    query_count: Arc<AtomicU64>,
    error_count: Arc<AtomicU64>,
    trace_ctx: Arc<ActiveTraceContext>,
    race_barrier: Arc<PgSelectWriteBarrier>,
    wire_events: Arc<Mutex<Vec<PgWireSqlEvent>>>,
) -> std::io::Result<()> {
    let mut upstream = TcpStream::connect(upstream_addr).await?;
    let _ = client.set_nodelay(true);
    let _ = upstream.set_nodelay(true);

    // 1. Handle initial PostgreSQL StartupMessage / SSLRequest / GSSENCRequest phase.
    loop {
        let mut len_buf = [0u8; 4];
        if client.read_exact(&mut len_buf).await.is_err() {
            return Ok(());
        }
        let msg_len = u32::from_be_bytes(len_buf) as usize;
        if !(8..=1_048_576).contains(&msg_len) {
            return Ok(());
        }
        let mut body = vec![0u8; msg_len - 4];
        client.read_exact(&mut body).await?;

        let code = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
        // SSLRequest (80877103) or GSSENCRequest (80877104): decline TLS on local loopback so wire capture stays clear.
        if code == 80877103 || code == 80877104 {
            client.write_all(b"N").await?;
            client.flush().await?;
            continue;
        }
        // CancelRequest (80877102): forward and close.
        upstream.write_all(&len_buf).await?;
        upstream.write_all(&body).await?;
        upstream.flush().await?;
        if code == 80877102 {
            return Ok(());
        }
        break;
    }

    // 2. Full-duplex PostgreSQL v3 message forwarding with query tracking.
    let (mut client_read, mut client_write) = client.into_split();
    let (mut up_read, mut up_write) = upstream.into_split();

    let pending: Arc<Mutex<VecDeque<PendingQuery>>> = Arc::new(Mutex::new(VecDeque::new()));
    let prepared: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));
    let portals: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));

    let pending_c2u = Arc::clone(&pending);
    let prepared_c2u = Arc::clone(&prepared);
    let portals_c2u = Arc::clone(&portals);
    let qc_c2u = Arc::clone(&query_count);

    let c2u = tokio::spawn(async move {
        let mut hdr = [0u8; 5];
        loop {
            if client_read.read_exact(&mut hdr).await.is_err() {
                break;
            }
            let tag = hdr[0];
            let msg_len = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
            if !(4..=64 * 1024 * 1024).contains(&msg_len) {
                break;
            }
            let mut payload = vec![0u8; msg_len - 4];
            if !payload.is_empty() && client_read.read_exact(&mut payload).await.is_err() {
                break;
            }

            match tag {
                b'Q' => {
                    // Simple Query: null-terminated SQL string.
                    let sql = String::from_utf8_lossy(
                        payload.split(|&b| b == 0).next().unwrap_or(&payload),
                    )
                    .trim()
                    .to_string();
                    if !sql.is_empty() {
                        let is_write = is_mutating_sql(&sql);
                        if is_write {
                            race_barrier.wait_before_write(conn_id).await;
                        }
                        let seq = qc_c2u.fetch_add(1, Ordering::Relaxed) + 1;
                        let (trace_id, parent_span_id) = parse_traceparent_comment(&sql)
                            .map(|(t, s)| (t, Some(s)))
                            .or_else(|| trace_ctx.current().map(|(t, s)| (t, Some(s))))
                            .unwrap_or_else(|| (random_hex_id(16, seq), None));
                        if let Ok(mut q) = pending_c2u.lock() {
                            q.push_back(PendingQuery {
                                seq,
                                sql,
                                is_write,
                                started_at: Instant::now(),
                                start_epoch_ms: now_epoch_ms(),
                                trace_id,
                                parent_span_id,
                            });
                        }
                    }
                }
                b'P' => {
                    // Extended Parse: stmt_name\0 query_sql\0 ...
                    let mut parts = payload.split(|&b| b == 0);
                    let stmt_name =
                        String::from_utf8_lossy(parts.next().unwrap_or(&[])).to_string();
                    let sql = String::from_utf8_lossy(parts.next().unwrap_or(&[]))
                        .trim()
                        .to_string();
                    if !sql.is_empty() {
                        if let Ok(mut p) = prepared_c2u.lock() {
                            p.insert(stmt_name, sql);
                        }
                    }
                }
                b'B' => {
                    // Extended Bind: portal_name\0 stmt_name\0 ...
                    let mut parts = payload.split(|&b| b == 0);
                    let portal_name =
                        String::from_utf8_lossy(parts.next().unwrap_or(&[])).to_string();
                    let stmt_name =
                        String::from_utf8_lossy(parts.next().unwrap_or(&[])).to_string();
                    if let Ok(p) = prepared_c2u.lock() {
                        if let Some(sql) = p.get(&stmt_name).cloned() {
                            if let Ok(mut pm) = portals_c2u.lock() {
                                pm.insert(portal_name, sql);
                            }
                        }
                    }
                }
                b'E' => {
                    // Extended Execute: portal_name\0 max_rows(4 bytes)
                    let portal_name =
                        String::from_utf8_lossy(payload.split(|&b| b == 0).next().unwrap_or(&[]))
                            .to_string();
                    let sql = portals_c2u
                        .lock()
                        .ok()
                        .and_then(|pm| pm.get(&portal_name).cloned())
                        .or_else(|| prepared_c2u.lock().ok().and_then(|p| p.get("").cloned()))
                        .unwrap_or_else(|| "EXECUTE".to_string());
                    let is_write = is_mutating_sql(&sql);
                    if is_write {
                        race_barrier.wait_before_write(conn_id).await;
                    }
                    let seq = qc_c2u.fetch_add(1, Ordering::Relaxed) + 1;
                    let (trace_id, parent_span_id) = parse_traceparent_comment(&sql)
                        .map(|(t, s)| (t, Some(s)))
                        .or_else(|| trace_ctx.current().map(|(t, s)| (t, Some(s))))
                        .unwrap_or_else(|| (random_hex_id(16, seq), None));
                    if let Ok(mut q) = pending_c2u.lock() {
                        q.push_back(PendingQuery {
                            seq,
                            sql,
                            is_write,
                            started_at: Instant::now(),
                            start_epoch_ms: now_epoch_ms(),
                            trace_id,
                            parent_span_id,
                        });
                    }
                }
                _ => {}
            }

            if up_write.write_all(&hdr).await.is_err() {
                break;
            }
            if !payload.is_empty() && up_write.write_all(&payload).await.is_err() {
                break;
            }
            if tag == b'X' {
                break;
            }
        }
    });

    let u2c = tokio::spawn(async move {
        let mut hdr = [0u8; 5];
        let mut seq_span = 0u64;
        loop {
            if up_read.read_exact(&mut hdr).await.is_err() {
                break;
            }
            let tag = hdr[0];
            let msg_len = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
            if !(4..=64 * 1024 * 1024).contains(&msg_len) {
                break;
            }
            let mut payload = vec![0u8; msg_len - 4];
            if !payload.is_empty() && up_read.read_exact(&mut payload).await.is_err() {
                break;
            }

            // CommandComplete ('C'), EmptyQueryResponse ('I'), or ErrorResponse ('E') completes one pending query.
            if matches!(tag, b'C' | b'I' | b'E') {
                let maybe_pending = pending.lock().ok().and_then(|mut q| q.pop_front());
                if let Some(pq) = maybe_pending {
                    let duration_ms =
                        (pq.started_at.elapsed().as_secs_f64() * 1000.0 * 1000.0).round() / 1000.0;
                    let is_error = tag == b'E';
                    if is_error {
                        error_count.fetch_add(1, Ordering::Relaxed);
                    }
                    seq_span += 1;
                    let mut attributes = BTreeMap::new();
                    attributes.insert("db.system".to_string(), "postgresql".to_string());
                    attributes.insert("db.statement".to_string(), pq.sql.clone());
                    attributes.insert("otel.span_kind".to_string(), "CLIENT".to_string());
                    attributes.insert(
                        "otel.start_epoch_ms".to_string(),
                        pq.start_epoch_ms.to_string(),
                    );
                    if let Some(pid) = pq.parent_span_id {
                        attributes.insert("parent_span_id".to_string(), pid);
                    }
                    if let Some(wl) = workload_label.as_deref() {
                        attributes.insert("workload.label".to_string(), wl.to_string());
                    }
                    if tag == b'C' {
                        let cmd_tag = String::from_utf8_lossy(
                            payload.split(|&b| b == 0).next().unwrap_or(&[]),
                        )
                        .trim()
                        .to_string();
                        if !cmd_tag.is_empty() {
                            attributes.insert("db.command_tag".to_string(), cmd_tag);
                        }
                    } else if tag == b'E' {
                        // Extract Postgres 'M' (message) field from ErrorResponse.
                        let mut i = 0;
                        while i < payload.len() && payload[i] != 0 {
                            let field_type = payload[i];
                            i += 1;
                            let start = i;
                            while i < payload.len() && payload[i] != 0 {
                                i += 1;
                            }
                            if field_type == b'M' {
                                let msg = String::from_utf8_lossy(&payload[start..i]).to_string();
                                attributes.insert("error.message".to_string(), msg);
                                break;
                            }
                            i += 1;
                        }
                    }

                    let op_name = extract_sql_operation(&pq.sql);
                    if let Ok(mut evs) = wire_events.lock() {
                        if evs.len() < 4096 {
                            evs.push(PgWireSqlEvent {
                                connection_id: conn_id,
                                seq: pq.seq,
                                sql: pq.sql.clone(),
                                operation: op_name.clone(),
                                is_write: pq.is_write,
                                is_error,
                                start_epoch_ms: pq.start_epoch_ms,
                                end_epoch_ms: now_epoch_ms(),
                            });
                        }
                    }

                    let span = SpanRecord {
                        trace_id: pq.trace_id,
                        span_id: random_hex_id(8, seq_span),
                        service_name: (*service_name).clone(),
                        operation_name: op_name,
                        http_route: None,
                        status_code: if is_error { 500 } else { 200 },
                        duration_ms,
                        is_error,
                        attributes,
                        recorded_at_utc: epoch_ms_to_rfc3339(pq.start_epoch_ms),
                    };
                    let _ = store.insert_spans(&[span]);
                }
            }

            if client_write.write_all(&hdr).await.is_err() {
                break;
            }
            if !payload.is_empty() && client_write.write_all(&payload).await.is_err() {
                break;
            }
        }
    });

    let _ = tokio::join!(c2u, u2c);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build_otel_replay_sessions;

    fn pg_frame(tag: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(5 + payload.len());
        out.push(tag);
        out.extend_from_slice(&((payload.len() + 4) as u32).to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    #[tokio::test]
    async fn pg_wire_proxy_captures_simple_and_extended_queries_and_nests_under_traceparent() {
        // Real loopback PostgreSQL v3 wire responder (speaks PG v3 framing over real TCP).
        let pg_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let pg_addr = pg_listener.local_addr().unwrap();

        let pg_server = tokio::spawn(async move {
            let (mut sock, _) = pg_listener.accept().await.unwrap();
            // Read StartupMessage
            let mut len_buf = [0u8; 4];
            sock.read_exact(&mut len_buf).await.unwrap();
            let len = u32::from_be_bytes(len_buf) as usize;
            let mut startup = vec![0u8; len - 4];
            sock.read_exact(&mut startup).await.unwrap();
            // Send AuthenticationOk ('R', 0) + ReadyForQuery ('Z', 'I')
            sock.write_all(&pg_frame(b'R', &0u32.to_be_bytes()))
                .await
                .unwrap();
            sock.write_all(&pg_frame(b'Z', b"I")).await.unwrap();

            let mut hdr = [0u8; 5];
            while sock.read_exact(&mut hdr).await.is_ok() {
                let tag = hdr[0];
                let msg_len = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
                let mut body = vec![0u8; msg_len - 4];
                if !body.is_empty() {
                    sock.read_exact(&mut body).await.unwrap();
                }
                match tag {
                    b'Q' => {
                        sock.write_all(&pg_frame(b'C', b"SELECT 42\0"))
                            .await
                            .unwrap();
                        sock.write_all(&pg_frame(b'Z', b"I")).await.unwrap();
                    }
                    b'P' => {
                        sock.write_all(&pg_frame(b'1', &[])).await.unwrap();
                    }
                    b'B' => {
                        sock.write_all(&pg_frame(b'2', &[])).await.unwrap();
                    }
                    b'E' => {
                        sock.write_all(&pg_frame(b'C', b"SELECT 1\0"))
                            .await
                            .unwrap();
                        sock.write_all(&pg_frame(b'Z', b"I")).await.unwrap();
                    }
                    b'X' => break,
                    _ => {}
                }
            }
        });

        let store = Arc::new(TelemetryStore::open_in_memory().unwrap());
        let trace_id = "abcdef0123456789abcdef0123456789".to_string();
        let root_span_id = "1122334455667788".to_string();

        // Seed parent HTTP span in TelemetryStore
        let mut root_attrs = BTreeMap::new();
        root_attrs.insert("http.method".to_string(), "GET".to_string());
        root_attrs.insert("http.route".to_string(), "/api/demo/listings".to_string());
        root_attrs.insert("otel.span_kind".to_string(), "SERVER".to_string());
        store
            .insert_spans(&[SpanRecord {
                trace_id: trace_id.clone(),
                span_id: root_span_id.clone(),
                service_name: "reassistant-web".to_string(),
                operation_name: "GET /api/demo/listings".to_string(),
                http_route: Some("/api/demo/listings".to_string()),
                status_code: 200,
                duration_ms: 15.0,
                is_error: false,
                attributes: root_attrs,
                recorded_at_utc: epoch_ms_to_rfc3339(now_epoch_ms() - 10),
            }])
            .unwrap();

        let trace_ctx = Arc::new(ActiveTraceContext::new());
        trace_ctx.set(trace_id.clone(), root_span_id.clone());

        let proxy = PgWireProxyHandle::start(
            pg_addr,
            "reassistant-web",
            Some("candidate".to_string()),
            Arc::clone(&store),
            Some(Arc::clone(&trace_ctx)),
        )
        .await
        .unwrap();

        // Real TCP client speaking PG v3 (SSLRequest -> 'N', StartupMessage, Simple 'Q', Extended P/B/E, Terminate 'X')
        let mut client = TcpStream::connect(proxy.addr()).await.unwrap();
        // SSLRequest
        let mut ssl_req = Vec::new();
        ssl_req.extend_from_slice(&8u32.to_be_bytes());
        ssl_req.extend_from_slice(&80877103u32.to_be_bytes());
        client.write_all(&ssl_req).await.unwrap();
        let mut ssl_resp = [0u8; 1];
        client.read_exact(&mut ssl_resp).await.unwrap();
        assert_eq!(ssl_resp[0], b'N');

        // StartupMessage v3.0
        let mut startup = Vec::new();
        startup.extend_from_slice(&12u32.to_be_bytes());
        startup.extend_from_slice(&196608u32.to_be_bytes());
        startup.extend_from_slice(&[0, 0, 0, 0]);
        client.write_all(&startup).await.unwrap();

        // Drain AuthOk + ReadyForQuery
        for _ in 0..2 {
            let mut h = [0u8; 5];
            client.read_exact(&mut h).await.unwrap();
            let l = u32::from_be_bytes([h[1], h[2], h[3], h[4]]) as usize;
            let mut b = vec![0u8; l - 4];
            client.read_exact(&mut b).await.unwrap();
        }

        // Simple Query
        client
            .write_all(&pg_frame(
                b'Q',
                b"SELECT id, price FROM listings WHERE city = 'Belgrade'\0",
            ))
            .await
            .unwrap();
        for _ in 0..2 {
            let mut h = [0u8; 5];
            client.read_exact(&mut h).await.unwrap();
            let l = u32::from_be_bytes([h[1], h[2], h[3], h[4]]) as usize;
            let mut b = vec![0u8; l - 4];
            client.read_exact(&mut b).await.unwrap();
        }

        // Extended Parse + Bind + Execute
        client
            .write_all(&pg_frame(
                b'P',
                b"s1\0SELECT count(*) FROM listing_filter_index\0\x00\x00",
            ))
            .await
            .unwrap();
        client
            .write_all(&pg_frame(b'B', b"p1\0s1\0\x00\x00\x00\x00\x00\x00"))
            .await
            .unwrap();
        client
            .write_all(&pg_frame(b'E', b"p1\0\x00\x00\x00\x00"))
            .await
            .unwrap();
        for _ in 0..4 {
            let mut h = [0u8; 5];
            client.read_exact(&mut h).await.unwrap();
            let l = u32::from_be_bytes([h[1], h[2], h[3], h[4]]) as usize;
            let mut b = vec![0u8; l - 4];
            client.read_exact(&mut b).await.unwrap();
        }

        client.write_all(&pg_frame(b'X', &[])).await.unwrap();
        drop(client);
        let _ = pg_server.await;

        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        assert_eq!(proxy.query_count(), 2);
        assert_eq!(proxy.error_count(), 0);
        proxy.shutdown().await;

        let sessions = build_otel_replay_sessions(&store, 5).unwrap();
        assert_eq!(sessions.len(), 1);
        let hops = &sessions[0].hops;
        assert_eq!(hops.len(), 3);
        assert_eq!(hops[0].protocol, "HTTP");
        assert_eq!(hops[0].depth, 0);
        assert_eq!(hops[0].child_count, 2);
        assert_eq!(hops[1].protocol, "SQL");
        assert_eq!(hops[1].depth, 1);
        assert_eq!(
            hops[1].parent_span_id.as_deref(),
            Some(root_span_id.as_str())
        );
        assert!(hops[1]
            .sql_statement
            .as_deref()
            .unwrap()
            .contains("FROM listings"));
        assert_eq!(hops[2].protocol, "SQL");
        assert_eq!(hops[2].depth, 1);
        assert!(hops[2]
            .sql_statement
            .as_deref()
            .unwrap()
            .contains("listing_filter_index"));
    }

    #[tokio::test]
    async fn pg_wire_select_before_write_barrier_aligns_concurrent_mutations_without_deadlock() {
        let pg_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let pg_addr = pg_listener.local_addr().unwrap();
        let upstream_tags: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let tags_bg = Arc::clone(&upstream_tags);

        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = pg_listener.accept().await else {
                    break;
                };
                let tags_conn = Arc::clone(&tags_bg);
                tokio::spawn(async move {
                    let mut len_buf = [0u8; 4];
                    if sock.read_exact(&mut len_buf).await.is_err() {
                        return;
                    }
                    let len = u32::from_be_bytes(len_buf) as usize;
                    let mut startup = vec![0u8; len - 4];
                    let _ = sock.read_exact(&mut startup).await;
                    let _ = sock.write_all(&pg_frame(b'R', &0u32.to_be_bytes())).await;
                    let _ = sock.write_all(&pg_frame(b'Z', b"I")).await;

                    let mut hdr = [0u8; 5];
                    while sock.read_exact(&mut hdr).await.is_ok() {
                        let tag = hdr[0];
                        let msg_len = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
                        let mut body = vec![0u8; msg_len - 4];
                        if !body.is_empty() && sock.read_exact(&mut body).await.is_err() {
                            break;
                        }
                        if tag == b'Q' {
                            let sql = String::from_utf8_lossy(
                                body.split(|&b| b == 0).next().unwrap_or(&[]),
                            )
                            .to_string();
                            tags_conn.lock().unwrap().push(sql);
                            let _ = sock.write_all(&pg_frame(b'C', b"OK\0")).await;
                            let _ = sock.write_all(&pg_frame(b'Z', b"I")).await;
                        } else if tag == b'X' {
                            break;
                        }
                    }
                });
            }
        });

        let store = Arc::new(TelemetryStore::open_in_memory().unwrap());
        let proxy = PgWireProxyHandle::start(pg_addr, "race-svc", None, store, None)
            .await
            .unwrap();
        proxy.enable_select_before_write_barrier(2, 120);
        let p_addr = proxy.addr();

        async fn run_pg_client(addr: SocketAddr, delay_select_ms: u64, label: &'static str) {
            let mut c = TcpStream::connect(addr).await.unwrap();
            let mut startup = Vec::new();
            startup.extend_from_slice(&12u32.to_be_bytes());
            startup.extend_from_slice(&196608u32.to_be_bytes());
            startup.extend_from_slice(&[0, 0, 0, 0]);
            c.write_all(&startup).await.unwrap();
            for _ in 0..2 {
                let mut h = [0u8; 5];
                c.read_exact(&mut h).await.unwrap();
                let l = u32::from_be_bytes([h[1], h[2], h[3], h[4]]) as usize;
                let mut b = vec![0u8; l - 4];
                c.read_exact(&mut b).await.unwrap();
            }
            if delay_select_ms > 0 {
                tokio::time::sleep(Duration::from_millis(delay_select_ms)).await;
            }
            c.write_all(&pg_frame(b'Q', format!("SELECT {label}\0").as_bytes()))
                .await
                .unwrap();
            for _ in 0..2 {
                let mut h = [0u8; 5];
                c.read_exact(&mut h).await.unwrap();
                let l = u32::from_be_bytes([h[1], h[2], h[3], h[4]]) as usize;
                let mut b = vec![0u8; l - 4];
                c.read_exact(&mut b).await.unwrap();
            }
            c.write_all(&pg_frame(b'Q', format!("UPDATE {label}\0").as_bytes()))
                .await
                .unwrap();
            for _ in 0..2 {
                let mut h = [0u8; 5];
                c.read_exact(&mut h).await.unwrap();
                let l = u32::from_be_bytes([h[1], h[2], h[3], h[4]]) as usize;
                let mut b = vec![0u8; l - 4];
                c.read_exact(&mut b).await.unwrap();
            }
            let _ = c.write_all(&pg_frame(b'X', &[])).await;
        }

        // Connection A executes SELECT immediately and tries UPDATE; Connection B executes SELECT 35ms later.
        // Without the wire barrier, A's UPDATE would arrive before B's SELECT.
        // With the wire barrier, BOTH SELECTs arrive upstream BEFORE either UPDATE!
        let (_, _) = tokio::join!(
            run_pg_client(p_addr, 0, "A"),
            run_pg_client(p_addr, 35, "B")
        );

        // Single non-contending connection C must NOT deadlock when no 2nd connection arrives (releases on 120ms timeout).
        run_pg_client(p_addr, 0, "LONE").await;

        let order = upstream_tags.lock().unwrap().clone();
        assert_eq!(order[0], "SELECT A");
        assert_eq!(order[1], "SELECT B");
        assert!(order[2].starts_with("UPDATE "));
        assert!(order[3].starts_with("UPDATE "));
        assert_eq!(proxy.recorded_sql_events().len(), 6);
        proxy.shutdown().await;
    }
}
