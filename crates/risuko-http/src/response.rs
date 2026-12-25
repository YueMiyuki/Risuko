use std::future::Future;

use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use http::header::CONTENT_LENGTH;
use http::{HeaderMap, StatusCode};
use http_body_util::BodyExt;
use serde::de::DeserializeOwned;
use tokio::time::Instant;
use url::Url;

use crate::body::RespBody;
use crate::error::{Error, Result};

const BUFFERED_LIMIT: usize = 32 * 1024 * 1024;
const DRAIN_BYTES: usize = 64 * 1024;

pub struct Response {
    status: StatusCode,
    headers: HeaderMap,
    url: Url,
    body: RespBody,
    deadline: Option<Instant>,
}

async fn before<F: Future>(deadline: Option<Instant>, future: F) -> Result<F::Output> {
    match deadline {
        Some(deadline) => tokio::time::timeout_at(deadline, future)
            .await
            .map_err(|_| Error::Timeout),
        None => Ok(future.await),
    }
}

impl Response {
    pub(crate) fn new(status: StatusCode, headers: HeaderMap, url: Url, body: RespBody) -> Self {
        Self {
            status,
            headers,
            url,
            body,
            deadline: None,
        }
    }

    pub(crate) fn set_deadline(&mut self, deadline: Option<Instant>) {
        self.deadline = deadline;
    }

    pub fn status(&self) -> StatusCode {
        self.status
    }

    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    pub fn url(&self) -> &Url {
        &self.url
    }

    pub fn content_length(&self) -> Option<u64> {
        self.headers
            .get(CONTENT_LENGTH)?
            .to_str()
            .ok()?
            .parse()
            .ok()
    }

    pub fn error_for_status(self) -> Result<Self> {
        if self.status.is_client_error() || self.status.is_server_error() {
            Err(Error::Status(self.status))
        } else {
            Ok(self)
        }
    }

    // The next piece of the body, or None at its end
    pub async fn chunk(&mut self) -> Result<Option<Bytes>> {
        loop {
            let Some(frame) = before(self.deadline, self.body.frame()).await? else {
                return Ok(None);
            };
            if let Ok(data) = frame?.into_data() {
                return Ok(Some(data));
            }
        }
    }

    // Ignores the deadline: every streaming caller has its own idle timer
    pub fn bytes_stream(self) -> impl Stream<Item = Result<Bytes>> + Send + 'static {
        self.body.into_data_stream()
    }

    pub async fn bytes(self) -> Result<Bytes> {
        self.bytes_limited(BUFFERED_LIMIT).await
    }

    pub async fn bytes_limited(mut self, max: usize) -> Result<Bytes> {
        let too_big = || Error::Body(format!("body exceeds {max} bytes"));
        if self.content_length().is_some_and(|n| n > max as u64) {
            return Err(too_big());
        }
        let mut out = Vec::new();
        while let Some(chunk) = self.chunk().await? {
            if out.len() + chunk.len() > max {
                return Err(too_big());
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out.into())
    }

    // As much of the start of the body as can be read, for error messages
    pub async fn snippet(mut self, max: usize) -> String {
        let mut out = Vec::new();
        while out.len() < max {
            let Ok(Some(chunk)) = self.chunk().await else {
                break;
            };
            out.extend_from_slice(&chunk[..chunk.len().min(max - out.len())]);
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    pub async fn text(self) -> Result<String> {
        self.text_limited(BUFFERED_LIMIT).await
    }

    pub async fn text_limited(self, max: usize) -> Result<String> {
        let bytes = self.bytes_limited(max).await?;
        String::from_utf8(bytes.into()).map_err(|e| Error::Decode(e.to_string()))
    }

    pub async fn json<T: DeserializeOwned>(self) -> Result<T> {
        let bytes = self.bytes().await?;
        serde_json::from_slice(&bytes).map_err(|e| Error::Decode(e.to_string()))
    }

    pub(crate) async fn drain_bounded(self) {
        let mut stream = self.body.into_data_stream();
        let mut seen = 0;
        while seen < DRAIN_BYTES {
            let Some(Ok(chunk)) = stream.next().await else {
                break;
            };
            seen += chunk.len();
        }
    }
}

impl std::fmt::Debug for Response {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Response")
            .field("status", &self.status)
            .field("url", &self.url.as_str())
            .finish()
    }
}
