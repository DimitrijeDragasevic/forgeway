//! Async PostgreSQL control-plane job queue (`FOR UPDATE SKIP LOCKED`), Ed25519-signed
//! action audit log, DSSE audit receipt store, and PR approval store (`product-plan.md §3, §3.6`).
//!
//! Per `product-plan.md §3`: *"Durable jobs run on a Postgres-backed queue, so a self-hosted
//! install needs only the binary and Postgres."*

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use chrono::{SecondsFormat, Utc};
use mf_forge_mcp::PrApprovalRecord;
use mf_gate::ReceiptSigner;
use mf_protocol::{now_utc_rfc3339, ControlJob, JobKind, JobStatus, SignedAuditReceipt};
use rustls::ClientConfig;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, ServerName};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{Mutex as AsyncMutex, RwLock as AsyncRwLock};
use tokio::task::JoinHandle;
use tokio_postgres::config::SslMode;
use tokio_postgres::tls::{ChannelBinding, MakeTlsConnect, TlsConnect, TlsStream};
use tokio_postgres::{Client, Config as PgConfig, NoTls, Row};
use tokio_rustls::client::TlsStream as RustlsClientStream;
use tokio_rustls::TlsConnector;

use crate::error::ControlError;
use crate::oidc_audit::{sign_action_audit_entry, AuditSurface, SignedActionAuditEntry};

/// PostgreSQL DDL statements creating the durable control-plane schema idempotently.
pub const POSTGRES_CONTROL_SCHEMA_DDL: &str = "
CREATE TABLE IF NOT EXISTS control_jobs (
    seq            BIGSERIAL PRIMARY KEY,
    job_id         TEXT NOT NULL UNIQUE,
    delivery_id    TEXT NOT NULL UNIQUE,
    kind           TEXT NOT NULL,
    status         TEXT NOT NULL,
    repo           TEXT NOT NULL,
    pr_number      BIGINT,
    commit_sha     TEXT NOT NULL,
    payload_json   TEXT NOT NULL,
    worker_id      TEXT,
    created_at_utc TEXT NOT NULL,
    updated_at_utc TEXT NOT NULL,
    attempts       INTEGER NOT NULL DEFAULT 0,
    last_error     TEXT
);

CREATE INDEX IF NOT EXISTS idx_pg_control_jobs_pending
    ON control_jobs (status, created_at_utc ASC, seq ASC);

CREATE TABLE IF NOT EXISTS control_audit_log (
    seq            BIGSERIAL PRIMARY KEY,
    audit_id       TEXT NOT NULL UNIQUE,
    timestamp_utc  TEXT NOT NULL,
    surface        TEXT NOT NULL,
    actor          TEXT NOT NULL,
    action         TEXT NOT NULL,
    target         TEXT NOT NULL,
    allowed        BOOLEAN NOT NULL,
    detail_json    TEXT NOT NULL,
    payload_sha256 TEXT NOT NULL,
    key_id         TEXT NOT NULL,
    signature_hex  TEXT NOT NULL,
    entry_json     TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_pg_control_audit_log_seq
    ON control_audit_log (seq DESC);

CREATE TABLE IF NOT EXISTS control_receipts (
    receipt_id               TEXT PRIMARY KEY,
    created_at_utc           TEXT NOT NULL,
    statement_sha256         TEXT NOT NULL,
    compliance_controls_json TEXT NOT NULL,
    payload_json             TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS control_pr_approvals (
    repo            TEXT NOT NULL,
    pr_number       BIGINT NOT NULL,
    commit_sha      TEXT NOT NULL,
    actor_handle    TEXT NOT NULL,
    approved        BOOLEAN NOT NULL,
    source          TEXT NOT NULL,
    recorded_at_utc TEXT NOT NULL,
    payload_json    TEXT NOT NULL,
    PRIMARY KEY (repo, pr_number, commit_sha)
);
";

/// `tokio-rustls` TLS stream wrapper implementing [`tokio_postgres::tls::TlsStream`].
pub struct RustlsPgStream<S> {
    inner: RustlsClientStream<S>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for RustlsPgStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for RustlsPgStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> TlsStream for RustlsPgStream<S> {
    fn channel_binding(&self) -> ChannelBinding {
        let (_, session) = self.inner.get_ref();
        if let Some(certs) = session.peer_certificates() {
            if let Some(leaf) = certs.first() {
                let digest = Sha256::digest(leaf.as_ref());
                return ChannelBinding::tls_server_end_point(digest.to_vec());
            }
        }
        ChannelBinding::none()
    }
}

/// Per-connection `TlsConnect` adapter driven by `tokio-rustls`.
pub struct RustlsPgConnect {
    connector: TlsConnector,
    server_name: ServerName<'static>,
}

impl<S> TlsConnect<S> for RustlsPgConnect
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    type Stream = RustlsPgStream<S>;
    type Error = io::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Stream, Self::Error>> + Send>>;

    fn connect(self, stream: S) -> Self::Future {
        Box::pin(async move {
            let tls_stream = self.connector.connect(self.server_name, stream).await?;
            Ok(RustlsPgStream { inner: tls_stream })
        })
    }
}

/// `MakeTlsConnect` factory backed by `rustls` (`webpki-roots` + optional custom enterprise CA PEM).
#[derive(Clone)]
pub struct RustlsPgMakeTls {
    config: Arc<ClientConfig>,
}

impl RustlsPgMakeTls {
    /// Builds a `rustls` TLS connector trusting Mozilla roots plus an optional PEM CA bundle.
    pub fn new(root_cert_pem: Option<&[u8]>) -> Result<Self, ControlError> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut root_store = rustls::RootCertStore::empty();
        root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());

        if let Some(pem_bytes) = root_cert_pem {
            if pem_bytes.is_empty() {
                return Err(ControlError::InvalidInput(
                    "PostgreSQL root certificate PEM must not be empty".to_string(),
                ));
            }
            let mut added = 0usize;
            for cert_res in CertificateDer::pem_slice_iter(pem_bytes) {
                let cert = cert_res.map_err(|e| {
                    ControlError::InvalidInput(format!(
                        "invalid PostgreSQL root certificate PEM: {e}"
                    ))
                })?;
                root_store.add(cert).map_err(|e| {
                    ControlError::InvalidInput(format!(
                        "failed adding PostgreSQL root certificate: {e}"
                    ))
                })?;
                added += 1;
            }
            if added == 0 {
                return Err(ControlError::InvalidInput(
                    "no X.509 certificates found in PostgreSQL CA PEM".to_string(),
                ));
            }
        }

        let cfg = ClientConfig::builder()
            .with_root_certificates(root_store)
            .with_no_client_auth();
        Ok(Self {
            config: Arc::new(cfg),
        })
    }
}

impl<S> MakeTlsConnect<S> for RustlsPgMakeTls
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    type Stream = RustlsPgStream<S>;
    type TlsConnect = RustlsPgConnect;
    type Error = io::Error;

    fn make_tls_connect(&mut self, domain: &str) -> Result<Self::TlsConnect, Self::Error> {
        let clean = domain.trim_matches(|c| c == '[' || c == ']').to_string();
        let server_name = ServerName::try_from(clean).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid PostgreSQL TLS server name `{domain}`: {e}"),
            )
        })?;
        Ok(RustlsPgConnect {
            connector: TlsConnector::from(Arc::clone(&self.config)),
            server_name,
        })
    }
}

fn is_loopback_or_unix_pg_config(cfg: &PgConfig) -> bool {
    let hosts = cfg.get_hosts();
    if hosts.is_empty() {
        return false;
    }
    hosts.iter().all(|h| match h {
        #[cfg(unix)]
        tokio_postgres::config::Host::Unix(_) => true,
        tokio_postgres::config::Host::Tcp(name) => {
            let lower = name
                .trim_matches(|c| c == '[' || c == ']')
                .to_ascii_lowercase();
            matches!(lower.as_str(), "localhost" | "127.0.0.1" | "::1")
        }
    })
}

/// Inspects the parsed PostgreSQL connection configuration to determine whether
/// `sslmode=disable` was genuinely requested (avoiding false positives from credentials or paths).
pub fn url_requests_sslmode_disable(url: &str) -> bool {
    url.trim()
        .parse::<PgConfig>()
        .map(|cfg| cfg.get_ssl_mode() == SslMode::Disable)
        .unwrap_or(false)
}

#[derive(Clone)]
struct PgConnectionSpec {
    postgres_url: String,
    root_cert_pem: Option<Vec<u8>>,
    use_tls: bool,
}

struct PgConnSlot {
    client: Arc<Client>,
    driver_handle: JoinHandle<()>,
}

/// Async PostgreSQL-backed control-plane job queue, signed audit log, and receipt/approval store.
pub struct PostgresControlStore {
    spec: PgConnectionSpec,
    slot: AsyncRwLock<PgConnSlot>,
    reconnect_lock: AsyncMutex<()>,
}

impl std::fmt::Debug for PostgresControlStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PostgresControlStore")
            .field("closed", &self.is_closed())
            .field("use_tls", &self.spec.use_tls)
            .finish_non_exhaustive()
    }
}

impl PostgresControlStore {
    /// Connects asynchronously to PostgreSQL enforcing TLS (`SslMode::Require` via `rustls`) by
    /// default. Cleartext `NoTls` is permitted only when `allow_insecure_notls` is `true` OR when
    /// `sslmode=disable` targets a local loopback / Unix-domain socket.
    pub async fn connect(
        postgres_url: &str,
        root_cert_pem: Option<&[u8]>,
        allow_insecure_notls: bool,
    ) -> Result<Self, ControlError> {
        let trimmed = postgres_url.trim();
        if trimmed.is_empty() {
            return Err(ControlError::InvalidInput(
                "postgres_url must not be empty".to_string(),
            ));
        }
        let parsed_cfg: PgConfig = trimmed.parse()?;
        if allow_insecure_notls || parsed_cfg.get_ssl_mode() == SslMode::Disable {
            if !allow_insecure_notls && !is_loopback_or_unix_pg_config(&parsed_cfg) {
                return Err(ControlError::InvalidInput(
                    "refusing cleartext `sslmode=disable` PostgreSQL connection to non-loopback host without `--postgres-insecure-notls`"
                        .to_string(),
                ));
            }
            return Self::connect_notls_unchecked(trimmed).await;
        }
        Self::connect_tls(trimmed, root_cert_pem).await
    }

    /// Connects asynchronously to PostgreSQL over `rustls` TLS (`SslMode::Require`), verifying
    /// server certificates against Mozilla roots + optional `root_cert_pem`.
    pub async fn connect_tls(
        postgres_url: &str,
        root_cert_pem: Option<&[u8]>,
    ) -> Result<Self, ControlError> {
        let trimmed = postgres_url.trim();
        if trimmed.is_empty() {
            return Err(ControlError::InvalidInput(
                "postgres_url must not be empty".to_string(),
            ));
        }
        let spec = PgConnectionSpec {
            postgres_url: trimmed.to_string(),
            root_cert_pem: root_cert_pem.map(|b| b.to_vec()),
            use_tls: true,
        };
        let slot = Self::dial_spec(&spec).await?;
        Ok(Self {
            spec,
            slot: AsyncRwLock::new(slot),
            reconnect_lock: AsyncMutex::new(()),
        })
    }

    /// Connects asynchronously to a local loopback or Unix-socket PostgreSQL server (`NoTls`),
    /// rejecting non-loopback remote hosts to prevent accidental cleartext credential transmission.
    pub async fn connect_notls(postgres_url: &str) -> Result<Self, ControlError> {
        let trimmed = postgres_url.trim();
        if trimmed.is_empty() {
            return Err(ControlError::InvalidInput(
                "postgres_url must not be empty".to_string(),
            ));
        }
        let parsed_cfg: PgConfig = trimmed.parse()?;
        if !is_loopback_or_unix_pg_config(&parsed_cfg) {
            return Err(ControlError::InvalidInput(
                "connect_notls refuses non-loopback PostgreSQL hosts; use `connect_tls` or `connect(..., true)`"
                    .to_string(),
            ));
        }
        Self::connect_notls_unchecked(trimmed).await
    }

    async fn connect_notls_unchecked(trimmed: &str) -> Result<Self, ControlError> {
        let spec = PgConnectionSpec {
            postgres_url: trimmed.to_string(),
            root_cert_pem: None,
            use_tls: false,
        };
        let slot = Self::dial_spec(&spec).await?;
        Ok(Self {
            spec,
            slot: AsyncRwLock::new(slot),
            reconnect_lock: AsyncMutex::new(()),
        })
    }

    async fn dial_spec(spec: &PgConnectionSpec) -> Result<PgConnSlot, ControlError> {
        if spec.use_tls {
            let mut cfg: PgConfig = spec.postgres_url.parse()?;
            if cfg.get_ssl_mode() == SslMode::Disable {
                return Err(ControlError::InvalidInput(
                    "connect_tls cannot be used with `sslmode=disable`".to_string(),
                ));
            }
            cfg.ssl_mode(SslMode::Require);
            let tls = RustlsPgMakeTls::new(spec.root_cert_pem.as_deref())?;
            let (client, connection) = cfg.connect(tls).await?;
            let driver_handle = tokio::spawn(async move {
                if let Err(err) = connection.await {
                    eprintln!("mf-control: postgres TLS connection driver exited: {err}");
                }
            });
            Ok(PgConnSlot {
                client: Arc::new(client),
                driver_handle,
            })
        } else {
            let (client, connection) = tokio_postgres::connect(&spec.postgres_url, NoTls).await?;
            let driver_handle = tokio::spawn(async move {
                if let Err(err) = connection.await {
                    eprintln!("mf-control: postgres connection driver exited: {err}");
                }
            });
            Ok(PgConnSlot {
                client: Arc::new(client),
                driver_handle,
            })
        }
    }

    /// Re-establishes the underlying PostgreSQL connection if it has closed or dropped.
    pub async fn reconnect_if_closed(&self) -> Result<Arc<Client>, ControlError> {
        {
            let guard = self.slot.read().await;
            if !guard.client.is_closed() && !guard.driver_handle.is_finished() {
                return Ok(Arc::clone(&guard.client));
            }
        }
        let _reconn_guard = self.reconnect_lock.lock().await;
        {
            let guard = self.slot.read().await;
            if !guard.client.is_closed() && !guard.driver_handle.is_finished() {
                return Ok(Arc::clone(&guard.client));
            }
        }
        let fresh = Self::dial_spec(&self.spec).await?;
        let fresh_client = Arc::clone(&fresh.client);
        let mut write_guard = self.slot.write().await;
        write_guard.driver_handle.abort();
        *write_guard = fresh;
        Ok(fresh_client)
    }

    /// Forces a fresh connection to PostgreSQL, replacing any dropped client handle.
    pub async fn reconnect(&self) -> Result<(), ControlError> {
        let _reconn_guard = self.reconnect_lock.lock().await;
        let fresh = Self::dial_spec(&self.spec).await?;
        let mut write_guard = self.slot.write().await;
        write_guard.driver_handle.abort();
        *write_guard = fresh;
        Ok(())
    }

    /// Returns `true` if the underlying PostgreSQL connection has closed.
    pub fn is_closed(&self) -> bool {
        match self.slot.try_read() {
            Ok(guard) => guard.client.is_closed() || guard.driver_handle.is_finished(),
            Err(_) => false,
        }
    }

    /// Executes `SELECT 1` to verify PostgreSQL liveness and readiness, automatically
    /// reconnecting once if the connection was dropped.
    pub async fn health_check(&self) -> Result<(), ControlError> {
        let client = self.reconnect_if_closed().await?;
        match client.query_one("SELECT 1", &[]).await {
            Ok(_) => Ok(()),
            Err(first_err) if client.is_closed() => {
                self.reconnect().await?;
                let retry_client = self.reconnect_if_closed().await?;
                retry_client
                    .query_one("SELECT 1", &[])
                    .await
                    .map(|_| ())
                    .map_err(|_| ControlError::from(first_err))
            }
            Err(err) => Err(err.into()),
        }
    }

    /// Creates `control_jobs`, `control_audit_log`, `control_receipts`, and
    /// `control_pr_approvals` tables and indexes idempotently.
    pub async fn ensure_schema(&self) -> Result<(), ControlError> {
        let client = self.reconnect_if_closed().await?;
        client.batch_execute(POSTGRES_CONTROL_SCHEMA_DDL).await?;
        Ok(())
    }

    /// Enqueues `job` using `job.job_id` as the idempotency `delivery_id`
    /// (`ON CONFLICT (delivery_id) DO NOTHING`), returning `Ok(true)` if inserted or
    /// `Ok(false)` if already recorded.
    pub async fn enqueue_job(&self, job: &ControlJob) -> Result<bool, ControlError> {
        self.enqueue_job_with_delivery_id(&job.job_id, job).await
    }

    /// Enqueues `job` keyed by `delivery_id` (`ON CONFLICT (delivery_id) DO NOTHING`),
    /// returning `Ok(true)` if newly inserted or `Ok(false)` on duplicate webhook delivery.
    pub async fn enqueue_job_with_delivery_id(
        &self,
        delivery_id: &str,
        job: &ControlJob,
    ) -> Result<bool, ControlError> {
        if delivery_id.trim().is_empty() {
            return Err(ControlError::InvalidInput(
                "delivery_id must not be empty".to_string(),
            ));
        }
        if job.job_id.trim().is_empty()
            || job.repo.trim().is_empty()
            || job.commit_sha.trim().is_empty()
        {
            return Err(ControlError::InvalidInput(
                "job_id, repo, and commit_sha must not be empty".to_string(),
            ));
        }

        let kind_str = job_kind_to_str(job.kind);
        let status_str = job_status_to_str(job.status);
        let pr_i64: Option<i64> = job.pr_number.map(|n| i64::try_from(n).unwrap_or(i64::MAX));
        let attempts_i32: i32 = i32::try_from(job.attempts).unwrap_or(i32::MAX);

        let client = self.reconnect_if_closed().await?;
        let affected = client
            .execute(
                "INSERT INTO control_jobs (
                     job_id, delivery_id, kind, status, repo, pr_number, commit_sha,
                     payload_json, worker_id, created_at_utc, updated_at_utc, attempts, last_error
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
                 ON CONFLICT (delivery_id) DO NOTHING",
                &[
                    &job.job_id,
                    &delivery_id,
                    &kind_str,
                    &status_str,
                    &job.repo,
                    &pr_i64,
                    &job.commit_sha,
                    &job.payload_json,
                    &job.worker_id,
                    &job.created_at_utc,
                    &job.updated_at_utc,
                    &attempts_i32,
                    &job.last_error,
                ],
            )
            .await?;

        Ok(affected == 1)
    }

    /// Atomically claims the oldest `pending` job using PostgreSQL `FOR UPDATE SKIP LOCKED`,
    /// transitioning it to `running`, assigning `worker_id`, and incrementing `attempts`.
    pub async fn claim_next_job(
        &self,
        worker_id: &str,
    ) -> Result<Option<ControlJob>, ControlError> {
        let worker_clean = worker_id.trim();
        if worker_clean.is_empty() {
            return Err(ControlError::InvalidInput(
                "worker_id must not be empty".to_string(),
            ));
        }

        let now = now_utc_rfc3339();
        let client = self.reconnect_if_closed().await?;
        let row_opt = client
            .query_opt(
                "WITH next_job AS (
                     SELECT job_id
                     FROM control_jobs
                     WHERE status = 'pending'
                     ORDER BY created_at_utc ASC, seq ASC
                     LIMIT 1
                     FOR UPDATE SKIP LOCKED
                 )
                 UPDATE control_jobs AS j
                 SET status = 'running',
                     worker_id = $1,
                     attempts = j.attempts + 1,
                     updated_at_utc = $2
                 FROM next_job
                 WHERE j.job_id = next_job.job_id
                 RETURNING j.job_id, j.kind, j.status, j.repo, j.pr_number, j.commit_sha,
                           j.payload_json, j.worker_id, j.created_at_utc, j.updated_at_utc,
                           j.attempts, j.last_error",
                &[&worker_clean, &now],
            )
            .await?;

        match row_opt {
            Some(row) => Ok(Some(pg_row_to_control_job(&row)?)),
            None => Ok(None),
        }
    }

    /// Marks `job_id` as `succeeded` if and only if it is currently `running` and leased by `worker_id`.
    pub async fn complete_job(&self, job_id: &str, worker_id: &str) -> Result<bool, ControlError> {
        let job_clean = job_id.trim();
        let worker_clean = worker_id.trim();
        if job_clean.is_empty() || worker_clean.is_empty() {
            return Ok(false);
        }

        let now = now_utc_rfc3339();
        let client = self.reconnect_if_closed().await?;
        let updated = client
            .execute(
                "UPDATE control_jobs
                 SET status = 'succeeded',
                     updated_at_utc = $1
                 WHERE job_id = $2 AND worker_id = $3 AND status = 'running'",
                &[&now, &job_clean, &worker_clean],
            )
            .await?;

        Ok(updated == 1)
    }

    /// Fetches a single [`ControlJob`] by `job_id`.
    pub async fn get_job(&self, job_id: &str) -> Result<Option<ControlJob>, ControlError> {
        let job_clean = job_id.trim();
        if job_clean.is_empty() {
            return Ok(None);
        }
        let client = self.reconnect_if_closed().await?;
        let row_opt = client
            .query_opt(
                "SELECT job_id, kind, status, repo, pr_number, commit_sha,
                        payload_json, worker_id, created_at_utc, updated_at_utc,
                        attempts, last_error
                 FROM control_jobs
                 WHERE job_id = $1",
                &[&job_clean],
            )
            .await?;
        match row_opt {
            Some(row) => Ok(Some(pg_row_to_control_job(&row)?)),
            None => Ok(None),
        }
    }

    /// Marks `job_id` as `failed` with `error_message` if and only if it is currently `running`
    /// and leased by `worker_id`.
    pub async fn fail_job(
        &self,
        job_id: &str,
        worker_id: &str,
        error_message: &str,
    ) -> Result<bool, ControlError> {
        let job_clean = job_id.trim();
        let worker_clean = worker_id.trim();
        if job_clean.is_empty() || worker_clean.is_empty() {
            return Ok(false);
        }
        let now = now_utc_rfc3339();
        let client = self.reconnect_if_closed().await?;
        let updated = client
            .execute(
                "UPDATE control_jobs
                 SET status = 'failed',
                     last_error = $1,
                     updated_at_utc = $2
                 WHERE job_id = $3 AND worker_id = $4 AND status = 'running'",
                &[&error_message, &now, &job_clean, &worker_clean],
            )
            .await?;
        Ok(updated == 1)
    }

    /// Reclaims stale `running` job leases whose `updated_at_utc` is older than
    /// `lease_timeout_secs`, transitioning them back to `pending` so another worker can run them.
    pub async fn reclaim_stale_leases(&self, lease_timeout_secs: i64) -> Result<u64, ControlError> {
        let timeout = lease_timeout_secs.max(1);
        let now = now_utc_rfc3339();
        let cutoff = (Utc::now() - chrono::Duration::seconds(timeout))
            .to_rfc3339_opts(SecondsFormat::Secs, true);
        let client = self.reconnect_if_closed().await?;
        let reclaimed = client
            .execute(
                "UPDATE control_jobs
                 SET status = 'pending',
                     worker_id = NULL,
                     updated_at_utc = $1,
                     last_error = COALESCE(last_error, 'lease expired and reclaimed')
                 WHERE status = 'running' AND updated_at_utc < $2",
                &[&now, &cutoff],
            )
            .await?;
        Ok(reclaimed)
    }

    /// Lists up to `limit` most recent [`ControlJob`] records (newest first).
    pub async fn list_jobs(&self, limit: usize) -> Result<Vec<ControlJob>, ControlError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let sql_limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let client = self.reconnect_if_closed().await?;
        let rows = client
            .query(
                "SELECT job_id, kind, status, repo, pr_number, commit_sha,
                        payload_json, worker_id, created_at_utc, updated_at_utc,
                        attempts, last_error
                 FROM control_jobs
                 ORDER BY seq DESC
                 LIMIT $1",
                &[&sql_limit],
            )
            .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push(pg_row_to_control_job(row)?);
        }
        Ok(out)
    }

    /// Signs a tamper-evident [`SignedActionAuditEntry`] with `signer` and persists it
    /// in `control_audit_log`.
    #[allow(clippy::too_many_arguments)]
    pub async fn record_signed_action(
        &self,
        signer: &ReceiptSigner,
        surface: AuditSurface,
        actor: &str,
        action: &str,
        target: &str,
        allowed: bool,
        detail: &Value,
    ) -> Result<SignedActionAuditEntry, ControlError> {
        let entry =
            sign_action_audit_entry(signer, surface, actor, action, target, allowed, detail)?;
        let entry_json = serde_json::to_string(&entry)?;
        let surface_str = entry.surface.as_str();

        let client = self.reconnect_if_closed().await?;
        client
            .execute(
                "INSERT INTO control_audit_log (
                     audit_id, timestamp_utc, surface, actor, action, target,
                     allowed, detail_json, payload_sha256, key_id, signature_hex, entry_json
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
                &[
                    &entry.audit_id,
                    &entry.timestamp_utc,
                    &surface_str,
                    &entry.actor,
                    &entry.action,
                    &entry.target,
                    &entry.allowed,
                    &entry.detail_json,
                    &entry.payload_sha256,
                    &entry.key_id,
                    &entry.signature_hex,
                    &entry_json,
                ],
            )
            .await?;

        Ok(entry)
    }

    /// Lists up to `limit` most recent [`SignedActionAuditEntry`] records from `control_audit_log`
    /// (newest first).
    pub async fn list_audit_entries(
        &self,
        limit: usize,
    ) -> Result<Vec<SignedActionAuditEntry>, ControlError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let sql_limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let client = self.reconnect_if_closed().await?;
        let rows = client
            .query(
                "SELECT entry_json
                 FROM control_audit_log
                 ORDER BY seq DESC
                 LIMIT $1",
                &[&sql_limit],
            )
            .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            let raw_json: String = row.try_get(0)?;
            out.push(serde_json::from_str::<SignedActionAuditEntry>(&raw_json)?);
        }
        Ok(out)
    }

    /// Upserts a [`SignedAuditReceipt`] into `control_receipts`.
    pub async fn save_receipt(&self, receipt: &SignedAuditReceipt) -> Result<(), ControlError> {
        let compliance_json = serde_json::to_string(&receipt.compliance_controls)?;
        let payload_json = serde_json::to_string(receipt)?;

        let client = self.reconnect_if_closed().await?;
        client
            .execute(
                "INSERT INTO control_receipts (
                     receipt_id, created_at_utc, statement_sha256,
                     compliance_controls_json, payload_json
                 ) VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (receipt_id) DO UPDATE SET
                     created_at_utc           = EXCLUDED.created_at_utc,
                     statement_sha256         = EXCLUDED.statement_sha256,
                     compliance_controls_json = EXCLUDED.compliance_controls_json,
                     payload_json             = EXCLUDED.payload_json",
                &[
                    &receipt.receipt_id,
                    &receipt.created_at_utc,
                    &receipt.statement_sha256,
                    &compliance_json,
                    &payload_json,
                ],
            )
            .await?;
        Ok(())
    }

    /// Lists up to `limit` most recent [`SignedAuditReceipt`] records from `control_receipts`.
    pub async fn list_receipts(
        &self,
        limit: usize,
    ) -> Result<Vec<SignedAuditReceipt>, ControlError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let sql_limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let client = self.reconnect_if_closed().await?;
        let rows = client
            .query(
                "SELECT payload_json
                 FROM control_receipts
                 ORDER BY created_at_utc DESC
                 LIMIT $1",
                &[&sql_limit],
            )
            .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            let raw: String = row.try_get(0)?;
            out.push(serde_json::from_str::<SignedAuditReceipt>(&raw)?);
        }
        Ok(out)
    }

    /// Upserts a human PR approval decision into `control_pr_approvals`.
    pub async fn record_pr_approval(
        &self,
        approval: &PrApprovalRecord,
    ) -> Result<(), ControlError> {
        let pr_i64 = i64::try_from(approval.pr_number).unwrap_or(i64::MAX);
        let payload_json = serde_json::to_string(approval)?;

        let client = self.reconnect_if_closed().await?;
        client
            .execute(
                "INSERT INTO control_pr_approvals (
                     repo, pr_number, commit_sha, actor_handle, approved,
                     source, recorded_at_utc, payload_json
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                 ON CONFLICT (repo, pr_number, commit_sha) DO UPDATE SET
                     actor_handle    = EXCLUDED.actor_handle,
                     approved        = EXCLUDED.approved,
                     source          = EXCLUDED.source,
                     recorded_at_utc = EXCLUDED.recorded_at_utc,
                     payload_json    = EXCLUDED.payload_json",
                &[
                    &approval.repo,
                    &pr_i64,
                    &approval.commit_sha,
                    &approval.actor_handle,
                    &approval.approved,
                    &approval.source,
                    &approval.recorded_at_utc,
                    &payload_json,
                ],
            )
            .await?;
        Ok(())
    }

    /// Fetches the recorded PR approval decision for `(repo, pr_number, commit_sha)`.
    pub async fn get_pr_approval(
        &self,
        repo: &str,
        pr_number: u64,
        commit_sha: &str,
    ) -> Result<Option<PrApprovalRecord>, ControlError> {
        let pr_i64 = i64::try_from(pr_number).unwrap_or(i64::MAX);
        let client = self.reconnect_if_closed().await?;
        let row_opt = client
            .query_opt(
                "SELECT payload_json
                 FROM control_pr_approvals
                 WHERE repo = $1 AND pr_number = $2 AND commit_sha = $3",
                &[&repo, &pr_i64, &commit_sha],
            )
            .await?;

        match row_opt {
            Some(row) => {
                let raw: String = row.try_get(0)?;
                Ok(Some(serde_json::from_str::<PrApprovalRecord>(&raw)?))
            }
            None => Ok(None),
        }
    }
}

fn pg_row_to_control_job(row: &Row) -> Result<ControlJob, ControlError> {
    let job_id: String = row.try_get(0)?;
    let kind_raw: String = row.try_get(1)?;
    let status_raw: String = row.try_get(2)?;
    let repo: String = row.try_get(3)?;
    let pr_number_raw: Option<i64> = row.try_get(4)?;
    let commit_sha: String = row.try_get(5)?;
    let payload_json: String = row.try_get(6)?;
    let worker_id: Option<String> = row.try_get(7)?;
    let created_at_utc: String = row.try_get(8)?;
    let updated_at_utc: String = row.try_get(9)?;
    let attempts_raw: i32 = row.try_get(10)?;
    let last_error: Option<String> = row.try_get(11)?;

    let kind = job_kind_from_str(&kind_raw)?;
    let status = job_status_from_str(&status_raw)?;
    let pr_number = pr_number_raw
        .map(|n| {
            u64::try_from(n)
                .map_err(|_| ControlError::InvalidInput(format!("negative pr_number in pg: {n}")))
        })
        .transpose()?;
    let attempts = u32::try_from(attempts_raw.max(0)).unwrap_or(u32::MAX);

    Ok(ControlJob {
        job_id,
        kind,
        status,
        repo,
        pr_number,
        commit_sha,
        payload_json,
        worker_id,
        created_at_utc,
        updated_at_utc,
        attempts,
        last_error,
    })
}

fn job_kind_to_str(kind: JobKind) -> &'static str {
    match kind {
        JobKind::PrProof => "pr_proof",
        JobKind::MergeGroupProof => "merge_group_proof",
        JobKind::IncidentRepro => "incident_repro",
    }
}

fn job_kind_from_str(raw: &str) -> Result<JobKind, ControlError> {
    match raw {
        "pr_proof" => Ok(JobKind::PrProof),
        "merge_group_proof" => Ok(JobKind::MergeGroupProof),
        "incident_repro" => Ok(JobKind::IncidentRepro),
        other => Err(ControlError::InvalidInput(format!(
            "unknown JobKind in postgres: {other}"
        ))),
    }
}

fn job_status_to_str(status: JobStatus) -> &'static str {
    match status {
        JobStatus::Pending => "pending",
        JobStatus::Running => "running",
        JobStatus::Succeeded => "succeeded",
        JobStatus::Failed => "failed",
    }
}

fn job_status_from_str(raw: &str) -> Result<JobStatus, ControlError> {
    match raw {
        "pending" => Ok(JobStatus::Pending),
        "running" => Ok(JobStatus::Running),
        "succeeded" => Ok(JobStatus::Succeeded),
        "failed" => Ok(JobStatus::Failed),
        other => Err(ControlError::InvalidInput(format!(
            "unknown JobStatus in postgres: {other}"
        ))),
    }
}
