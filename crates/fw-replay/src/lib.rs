//! Subsystem 3: L7 recording reverse proxy, outbound egress stub server,
//! and Tri-Fork (`Base-A`, `Base-B`, `Candidate`) differential proof engine.

pub mod concurrency_prover;
pub mod db_state_diff;
mod http_client;
pub mod migration_prover;
pub mod pbt_explorer;
pub mod recorder;
pub mod scrub;
pub mod stub_server;
pub mod trifork;

pub use concurrency_prover::*;
pub use db_state_diff::*;
pub use migration_prover::*;
pub use pbt_explorer::*;
pub use recorder::*;
pub use scrub::*;
pub use stub_server::*;
pub use trifork::*;

/// Errors returned by the `fw-replay` L7 proxy, stub server, corpus persistence,
/// and Tri-Fork differential proof engine.
#[derive(Debug, thiserror::Error)]
pub enum ReplayError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("PostgreSQL error: {0}")]
    Postgres(String),

    #[error("TLS error: {0}")]
    Tls(String),

    #[error("invalid URI `{uri}`: {reason}")]
    InvalidUri { uri: String, reason: String },

    #[error("HTTP message construction error: {0}")]
    Http(String),

    #[error("hyper protocol error: {0}")]
    Hyper(#[from] hyper::Error),

    #[error("upstream HTTP request to `{target}` failed: {reason}")]
    Upstream { target: String, reason: String },

    #[error("invalid replay input: {0}")]
    InvalidInput(String),
}

impl From<http::Error> for ReplayError {
    fn from(err: http::Error) -> Self {
        Self::Http(err.to_string())
    }
}

impl From<http::uri::InvalidUri> for ReplayError {
    fn from(err: http::uri::InvalidUri) -> Self {
        Self::Http(err.to_string())
    }
}

impl From<http::header::InvalidHeaderName> for ReplayError {
    fn from(err: http::header::InvalidHeaderName) -> Self {
        Self::Http(err.to_string())
    }
}

impl From<http::header::InvalidHeaderValue> for ReplayError {
    fn from(err: http::header::InvalidHeaderValue) -> Self {
        Self::Http(err.to_string())
    }
}

impl From<http::method::InvalidMethod> for ReplayError {
    fn from(err: http::method::InvalidMethod) -> Self {
        Self::Http(err.to_string())
    }
}

impl From<http::status::InvalidStatusCode> for ReplayError {
    fn from(err: http::status::InvalidStatusCode) -> Self {
        Self::Http(err.to_string())
    }
}
