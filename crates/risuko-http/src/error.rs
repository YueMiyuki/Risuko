use thiserror::Error;

#[derive(Error, Debug)]
pub enum Error {
    #[error("invalid url: {0}")]
    Url(String),
    #[error("builder error: {0}")]
    Builder(String),
    #[error("connection error: {0}")]
    Connect(String),
    #[error("connection timed out: {0}")]
    ConnectTimeout(String),
    #[error("SOCKS5 required for UDP proxying")]
    Socks5Required,
    #[error("proxy authentication failed: {0}")]
    ProxyAuthentication(String),
    #[error("proxy protocol error: {0}")]
    ProxyProtocol(String),
    #[error("proxy timeout: {0}")]
    ProxyTimeout(String),
    #[error("proxy protocol error: SOCKS5 UDP association closed")]
    AssociationClosed,
    #[error("request error: {0}")]
    Request(String),
    #[error("redirect error: {0}")]
    Redirect(String),
    #[error("body error: {0}")]
    Body(String),
    #[error("decode error: {0}")]
    Decode(String),
    #[error("encode error: {0}")]
    Encode(String),
    #[error("dns error: no records found")]
    NoRecords,
    #[error("timeout")]
    Timeout,
    #[error("HTTP status {0}")]
    Status(http::StatusCode),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("tls error: {0}")]
    Tls(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    // Not Clone: callers match on the variant and move the io::Error out of it
    pub(crate) fn duplicate(&self) -> Self {
        match self {
            Self::Url(m) => Self::Url(m.clone()),
            Self::Builder(m) => Self::Builder(m.clone()),
            Self::Connect(m) => Self::Connect(m.clone()),
            Self::ConnectTimeout(m) => Self::ConnectTimeout(m.clone()),
            Self::Socks5Required => Self::Socks5Required,
            Self::ProxyAuthentication(m) => Self::ProxyAuthentication(m.clone()),
            Self::ProxyProtocol(m) => Self::ProxyProtocol(m.clone()),
            Self::ProxyTimeout(m) => Self::ProxyTimeout(m.clone()),
            Self::AssociationClosed => Self::AssociationClosed,
            Self::Request(m) => Self::Request(m.clone()),
            Self::Redirect(m) => Self::Redirect(m.clone()),
            Self::Body(m) => Self::Body(m.clone()),
            Self::Decode(m) => Self::Decode(m.clone()),
            Self::Encode(m) => Self::Encode(m.clone()),
            Self::NoRecords => Self::NoRecords,
            Self::Timeout => Self::Timeout,
            Self::Status(status) => Self::Status(*status),
            Self::Io(error) => Self::Io(match error.raw_os_error() {
                Some(code) => std::io::Error::from_raw_os_error(code),
                None => std::io::Error::new(error.kind(), error.to_string()),
            }),
            Self::Tls(m) => Self::Tls(m.clone()),
        }
    }
}

impl From<hyper_util::client::legacy::Error> for Error {
    fn from(e: hyper_util::client::legacy::Error) -> Self {
        let mut message = e.to_string();
        let mut source = std::error::Error::source(&e);
        while let Some(cause) = source {
            if let Some(error) = cause.downcast_ref::<Error>() {
                return error.duplicate();
            }
            message.push_str(": ");
            message.push_str(&cause.to_string());
            source = cause.source();
        }
        Error::Request(message)
    }
}

impl From<hyper::Error> for Error {
    fn from(e: hyper::Error) -> Self {
        Error::Request(e.to_string())
    }
}
