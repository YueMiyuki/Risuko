use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum HttpError {
    Cancelled,
    Status(u16),
    ProbeStatus(u16),
    ProbeTimeout,
    Cloudflare { host: String, status: u16 },
    // The message says which request failed
    Network(String),
    Source(String),
    Changed(&'static str),
    Storage(String),
    Stale(&'static str),
    NoRecord(String),
    Failed(String),
}

pub const CLOUDFLARE_MARKER: &str = "[cloudflare-challenge]";

impl HttpError {
    pub(super) fn is_transport(&self) -> bool {
        matches!(self, Self::Network(_) | Self::ProbeTimeout)
    }

    // `is_sole_source` allows waiting out a busy server when no other mirror can take over
    pub(super) fn is_temporary(&self, is_sole_source: bool) -> bool {
        match self {
            Self::Status(412) | Self::Network(_) => true,
            Self::Status(408 | 425 | 429 | 500 | 502 | 503 | 504) => is_sole_source,
            _ => false,
        }
    }
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("Download cancelled"),
            Self::Status(status) => write!(f, "HTTP error: {status}"),
            Self::ProbeStatus(status) => write!(f, "Range probe HTTP error: {status}"),
            Self::ProbeTimeout => f.write_str("Range probe timed out"),
            Self::Cloudflare { host, status } => {
                write!(f, "{CLOUDFLARE_MARKER} host={host} status={status}")
            }
            Self::Changed(what) => write!(f, "Server file changed ({what}), aborting download"),
            Self::Stale(detail) => {
                write!(f, "Download will retry: stale partial file removed{detail}")
            }
            Self::NoRecord(why) => write!(f, "cannot save which pieces are done: {why}"),
            Self::Network(message)
            | Self::Source(message)
            | Self::Storage(message)
            | Self::Failed(message) => f.write_str(message),
        }
    }
}

impl From<String> for HttpError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_single_connection_retries_only_temporary_failures() {
        for status in [429, 503] {
            assert!(HttpError::Status(status).is_temporary(true), "{status}");
            assert!(!HttpError::Status(status).is_temporary(false), "{status}");
        }
        assert!(HttpError::Status(412).is_temporary(false));
        for status in [403, 404, 416] {
            assert!(!HttpError::Status(status).is_temporary(true), "{status}");
        }
        assert!(!HttpError::Storage("Write failed: disk full".into()).is_temporary(true));
    }
}
