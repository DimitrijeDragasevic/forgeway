use fw_protocol::ProtocolError;

/// Error type for the Forgeway Web Console (`forgeway ui`), Web Push engine, and Terminal UI (`forgeway tui`).
#[derive(Debug, thiserror::Error)]
pub enum UiError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("json serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("http server error: {0}")]
    Http(String),

    #[error("web push error: {0}")]
    WebPush(String),

    #[error("terminal ui error: {0}")]
    Terminal(String),

    #[error("protocol error: {0}")]
    Protocol(#[from] ProtocolError),
}

impl From<UiError> for ProtocolError {
    fn from(err: UiError) -> Self {
        match err {
            UiError::Protocol(protocol_err) => protocol_err,
            UiError::Json(json_err) => Self::Serialization(json_err.to_string()),
            other => Self::Operation(other.to_string()),
        }
    }
}
