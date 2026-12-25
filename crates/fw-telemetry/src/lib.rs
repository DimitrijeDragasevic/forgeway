//! Subsystem 1 (`fw-telemetry`): OTLP Telemetry Gateway, Prometheus Text Scraper,
//! Generated Perses Observability, Alarms Engine with Escalation Schedules, and
//! Local AWS Emulator (`product-plan.md §2, §3.8, §3.10, §7 Slices 8 & 9`).

pub mod alarms;
pub mod aws_emulator;
pub mod clickhouse;
pub mod cpu_profile;
pub mod gateway;
pub mod genai;
pub mod observability;
pub mod otlp_proto;
pub mod pg_proxy;
pub mod profiler;
pub mod prometheus;
pub mod promql;
pub mod replay_timeline;
pub mod stats;
pub mod store;

pub use alarms::*;
pub use aws_emulator::*;
pub use clickhouse::*;
pub use cpu_profile::*;
pub use gateway::*;
pub use genai::*;
pub use observability::*;
pub use otlp_proto::*;
pub use pg_proxy::*;
pub use profiler::*;
pub use prometheus::*;
pub use promql::*;
pub use replay_timeline::*;
pub use stats::*;
pub use store::*;

/// Errors returned by the `fw-telemetry` store, Prometheus parser/scraper,
/// OTLP HTTP/Protobuf/gRPC gateway, ClickHouse client, PromQL engine,
/// Perses observability generator, alarms engine, and AWS emulator.
#[derive(Debug, thiserror::Error)]
pub enum TelemetryError {
    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("invalid telemetry payload: {0}")]
    InvalidPayload(String),

    #[error("payload too large: {0}")]
    PayloadTooLarge(String),

    #[error("invalid URI `{uri}`: {reason}")]
    InvalidUri { uri: String, reason: String },

    #[error("upstream HTTP error talking to `{target}`: {reason}")]
    Upstream { target: String, reason: String },

    #[error("unsafe filesystem path `{path}`: {reason}")]
    UnsafePath { path: String, reason: String },

    #[error("refusing to overwrite existing file `{path}`")]
    FileAlreadyExists { path: String },

    #[error("not found: {0}")]
    NotFound(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("HTTP construction error: {0}")]
    Http(#[from] http::Error),

    #[error("mutex poisoned: {0}")]
    LockPoisoned(String),

    #[error("protocol error: {0}")]
    Protocol(#[from] fw_protocol::ProtocolError),
}

impl From<TelemetryError> for fw_protocol::ProtocolError {
    fn from(err: TelemetryError) -> Self {
        match err {
            TelemetryError::Json(e) => fw_protocol::ProtocolError::Serialization(e.to_string()),
            TelemetryError::Protocol(p) => p,
            other => fw_protocol::ProtocolError::Operation(other.to_string()),
        }
    }
}
