//! Subsystem 4: Zero-patch deterministic CDP browser controller
//! (`chrome-headless-shell --deterministic-mode` and stock headless Chrome),
//! pure-Rust PNG codec & visual diff renderer, live process supervisor,
//! recorded user session replay, Mode-5 ordered network queue, and Twin-Fork `DeFlaker`.

#![forbid(unsafe_code)]

pub mod boundary_fuzzer;
pub mod cdp;
pub mod deflaker;
pub mod injection;
pub mod pixel;
pub mod png_codec;
pub mod session;
pub mod supervisor;

pub use boundary_fuzzer::*;
pub use cdp::*;
pub use deflaker::*;
pub use injection::*;
pub use pixel::*;
pub use png_codec::*;
pub use session::*;
pub use supervisor::*;

use fw_protocol::ProtocolError;

/// Errors produced by the deterministic CDP browser harness, PNG codec,
/// process supervisor, session replayer, and Twin-Fork `DeFlaker`.
#[derive(Debug, thiserror::Error)]
pub enum BrowserError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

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

    #[error("PNG codec error: {0}")]
    PngCodec(String),

    #[error("Chromium binary not found: {0}")]
    BinaryNotFound(String),

    #[error("browser supervisor error: {0}")]
    ProcessSpawn(String),

    #[error("session assertion failed on '{selector}': expected substring '{expected_substring}', got '{actual}'")]
    AssertionFailed {
        selector: String,
        expected_substring: String,
        actual: String,
    },

    #[error("session replay error: {0}")]
    SessionReplay(String),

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
