//! Subsystem 4: Zero-patch deterministic CDP browser controller
//! (`chrome-headless-shell --deterministic-mode`) and Twin-Fork `DeFlaker`.

pub mod cdp;
pub mod deflaker;
pub mod injection;
pub mod pixel;

pub use cdp::*;
pub use deflaker::*;
pub use injection::*;
pub use pixel::*;

use mf_protocol::ProtocolError;

/// Errors produced by the deterministic CDP browser harness and Twin-Fork `DeFlaker`.
#[derive(Debug, thiserror::Error)]
pub enum BrowserError {
    #[error("websocket transport error: {0}")]
    WebSocket(String),

    #[error("CDP protocol error: {0}")]
    CdpProtocol(String),

    #[error("CDP command '{method}' failed ({code}): {message}")]
    CdpCommand {
        method: String,
        code: i64,
        message: String,
    },

    #[error("CDP session closed unexpectedly")]
    SessionClosed,

    #[error("CDP command timed out: {0}")]
    Timeout(String),

    #[error("JSON serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("base64 decode error: {0}")]
    Base64Decode(#[from] base64::DecodeError),

    #[error("RGBA buffer size mismatch: base={base_len} bytes, candidate={candidate_len} bytes")]
    BufferSizeMismatch {
        base_len: usize,
        candidate_len: usize,
    },

    #[error("RGBA buffer length ({len}) is not a multiple of 4")]
    UnalignedRgbaBuffer { len: usize },

    #[error("route capture count mismatch: base={base_len}, other={other_len}")]
    RouteCountMismatch { base_len: usize, other_len: usize },

    #[error("route order mismatch: expected '{expected}', got '{actual}'")]
    RouteMismatch { expected: String, actual: String },

    #[error("invalid browser input: {0}")]
    InvalidInput(String),
}

impl From<tokio_tungstenite::tungstenite::Error> for BrowserError {
    fn from(err: tokio_tungstenite::tungstenite::Error) -> Self {
        Self::WebSocket(err.to_string())
    }
}

impl From<BrowserError> for ProtocolError {
    fn from(err: BrowserError) -> Self {
        Self::Operation(err.to_string())
    }
}
