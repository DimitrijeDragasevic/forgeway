use mf_protocol::ProtocolError;

/// Error type for the Makefast Web Console (`makefast ui`) and Terminal UI (`makefast tui`).
#[derive(Debug, thiserror::Error)]
pub enum UiError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("json serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("http server error: {0}")]
    Http(String),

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
