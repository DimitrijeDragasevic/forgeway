//! Subsystem 2: Copy-on-Write storage driver, Shadow-Masked PII stream
//! transformer, and network-sealed Postgres/service fork lifecycle.

pub mod aurora;
pub mod cluster;
pub mod compute;
pub mod isolation;
pub mod live_db;
pub mod manager;
pub mod masker;
pub mod microvm;
pub mod postgres;
pub mod standin;
pub mod storage;
pub mod subset;

pub use aurora::*;
pub use cluster::*;
pub use compute::*;
pub use isolation::*;
pub use live_db::*;
pub use manager::*;
pub use masker::*;
pub use microvm::*;
pub use postgres::*;
pub use standin::*;
pub use storage::*;
pub use subset::*;

/// Errors returned by Copy-on-Write storage, PII masking, PostgreSQL fork
/// preparation, and fork lifecycle management.
#[derive(Debug, thiserror::Error)]
pub enum ForkError {
    #[error("invalid fork id `{0}`: must be non-empty [A-Za-z0-9._-] without path traversal")]
    InvalidForkId(String),

    #[error("invalid source directory `{0}`: must exist and be a directory")]
    InvalidSourceDir(String),

    #[error("invalid target directory `{0}`: {1}")]
    InvalidTargetDir(String, String),

    #[error("fork already exists: {0}")]
    ForkAlreadyExists(String),

    #[error("storage backend `{backend}` failed: {reason}")]
    BackendFailed { backend: String, reason: String },

    #[error("postgres configuration failed at `{path}`: {reason}")]
    PostgresConfig { path: String, reason: String },

    #[error("symlink rejected at `{path}`: {reason}")]
    SymlinkRejected { path: String, reason: String },

    #[error("{driver} API `{endpoint}` failed (HTTP {status}): {body}")]
    HypervisorApi {
        driver: &'static str,
        endpoint: String,
        status: u16,
        body: String,
    },

    #[error("compute fork `{backend}` failed: {reason}")]
    ComputeFork {
        backend: &'static str,
        reason: String,
    },

    #[error("Neon API failed (HTTP {status}): {message}")]
    NeonApi { status: u16, message: String },

    #[error("AWS Aurora RDS API failed (HTTP {status}, {code}): {message}")]
    AuroraApi {
        status: u16,
        code: String,
        message: String,
    },

    #[error("PostgreSQL live probe failed: {reason}")]
    PostgresConnect { reason: String },

    #[error("PostgreSQL PII masking failed: {reason}")]
    PostgresMasking { reason: String },

    #[error("PostgreSQL relational subsetting failed: {reason}")]
    PostgresSubset { reason: String },

    #[error("network isolation failed: {reason}")]
    IsolationFailed { reason: String },

    #[error("stand-in server failed: {0}")]
    StandinServer(String),

    #[error("cluster fork failed: {reason}")]
    ClusterFork { reason: String },

    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("I/O error at `{path}`: {source}")]
    IoPath {
        path: String,
        #[source]
        source: std::io::Error,
    },

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

impl ForkError {
    pub(crate) fn io_at(path: impl AsRef<std::path::Path>, source: std::io::Error) -> Self {
        Self::IoPath {
            path: path.as_ref().display().to_string(),
            source,
        }
    }
}

impl From<ForkError> for mf_protocol::ProtocolError {
    fn from(err: ForkError) -> Self {
        mf_protocol::ProtocolError::Operation(err.to_string())
    }
}
