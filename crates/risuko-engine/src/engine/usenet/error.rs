use std::io;

use super::nntp::{MAX_ARTICLE_BYTES, MAX_LINE};

#[derive(Debug, Clone, thiserror::Error)]
pub enum NntpError {
    #[error("NNTP profile is invalid: {0}")]
    InvalidProfile(String),
    #[error("NNTP connection timed out")]
    Timeout,
    #[error("Download cancelled")]
    Cancelled,
    #[error("NNTP connection capacity is currently unavailable")]
    CapacityUnavailable,
    #[error("NNTP I/O error: {0}")]
    Io(String),
    #[error("NNTP TLS error: {0}")]
    Tls(String),
    #[error("NNTP protocol error ({code}): {message}")]
    Protocol { code: u16, message: String },
    #[error("NNTP service unavailable ({code}): {message}")]
    ServiceUnavailable { code: u16, message: String },
    #[error("NNTP authentication failed ({code}): {message}")]
    AuthenticationFailed { code: u16, message: String },
    #[error("NNTP article is unavailable ({code}): {message}")]
    ArticleUnavailable { code: u16, message: String },
    #[error("NNTP article has invalid yEnc data: {message}")]
    ArticleCorrupt { message: String },
    #[error("NNTP response line exceeds the {MAX_LINE} byte limit")]
    ResponseTooLong,
    #[error("NNTP article exceeds the {MAX_ARTICLE_BYTES} byte limit")]
    ArticleTooLarge,
}

impl From<io::Error> for NntpError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

impl NntpError {
    pub(super) fn is_permanent(&self) -> bool {
        matches!(
            self,
            Self::InvalidProfile(_)
                | Self::Cancelled
                | Self::Protocol { .. }
                | Self::ResponseTooLong
                | Self::ArticleTooLarge
        )
    }

    // A plan may allow fewer connections than configured
    pub(super) fn is_refused_login(&self) -> bool {
        matches!(
            self,
            Self::Timeout
                | Self::Io(_)
                | Self::Tls(_)
                | Self::ServiceUnavailable { .. }
                | Self::AuthenticationFailed { .. }
        )
    }

    pub(super) fn is_worth_a_retry(&self) -> bool {
        matches!(
            self,
            Self::Io(_) | Self::Timeout | Self::ServiceUnavailable { .. }
        )
    }

    // What a server does to a connection that was left idle for too long
    pub(super) fn is_dropped_idle(&self) -> bool {
        matches!(
            self,
            Self::Io(_)
                | Self::Timeout
                | Self::ServiceUnavailable { code: 400, .. }
                | Self::AuthenticationFailed { code: 480, .. }
        )
    }
}

pub(super) fn protocol(message: &str) -> NntpError {
    NntpError::Protocol {
        code: 0,
        message: message.into(),
    }
}

pub(super) fn response_error(code: u16, context: &str) -> NntpError {
    match code {
        480..=483 => NntpError::AuthenticationFailed {
            code,
            message: "server requires or rejected authentication".into(),
        },
        400 | 401 | 403 | 502 | 503 => NntpError::ServiceUnavailable {
            code,
            message: context.into(),
        },
        _ => NntpError::Protocol {
            code,
            message: context.into(),
        },
    }
}

pub(super) fn article_error(code: u16) -> NntpError {
    // 420 and 451 are what some providers answer for removed posts
    if matches!(code, 412 | 420 | 423 | 430 | 451) {
        NntpError::ArticleUnavailable {
            code,
            message: "article is not available from this provider".into(),
        }
    } else {
        response_error(code, "ARTICLE failed")
    }
}
