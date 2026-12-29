use std::sync::Arc;

#[derive(Debug, Clone, thiserror::Error)]
pub enum SlskError {
    #[error("{0}")]
    Io(Arc<std::io::Error>),
    #[error("malformed message: {0}")]
    Malformed(&'static str),
    #[error("login rejected: {0}")]
    LoginRejected(String),
    #[error("not connected to the Soulseek server")]
    Disconnected,
    #[error("cannot reach {0}")]
    PeerUnreachable(String),
    #[error(
        "cannot reach {0}: you share a public address and your router does not loop back to it"
    )]
    SameNetwork(String),
    #[error("{0} is offline")]
    UserOffline(String),
    #[error("{0}")]
    Denied(String),
    #[error("timed out: {0}")]
    Timeout(&'static str),
    #[error("{0} closed the connection before sending the list")]
    Closed(String),
    #[error("the shared list is too large")]
    ShareListTooLarge,
    #[error("cancelled")]
    Cancelled,
    #[error("{0}")]
    Invalid(String),
}

impl From<std::io::Error> for SlskError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(Arc::new(error))
    }
}
