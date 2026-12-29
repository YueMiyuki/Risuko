use std::time::Duration;

use bytes::Bytes;
use http::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE};
use http::Method;
use serde::Serialize;
use url::Url;

use crate::body::ReqBody;
use crate::client::Client;
use crate::error::{Error, Result};
use crate::response::Response;

pub struct RequestBuilder {
    client: Client,
    pub(crate) method: Method,
    pub(crate) url: Result<Url>,
    pub(crate) headers: HeaderMap,
    pub(crate) body: ReqBody,
    pub(crate) timeout: Option<Duration>,
}

impl RequestBuilder {
    pub(crate) fn new(client: Client, method: Method, url: Result<Url>) -> Self {
        Self {
            client,
            method,
            url,
            headers: HeaderMap::new(),
            body: ReqBody::Empty,
            timeout: None,
        }
    }

    pub fn header<K, V>(mut self, key: K, value: V) -> Self
    where
        HeaderName: TryFrom<K>,
        HeaderValue: TryFrom<V>,
    {
        match (HeaderName::try_from(key), HeaderValue::try_from(value)) {
            (Ok(k), Ok(v)) => {
                self.headers.insert(k, v);
            }
            _ => tracing::warn!("ignoring invalid header"),
        }
        self
    }

    pub fn headers(mut self, headers: HeaderMap) -> Self {
        for (k, v) in &headers {
            self.headers.append(k.clone(), v.clone());
        }
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    pub fn body(mut self, body: impl Into<Bytes>) -> Self {
        self.body = ReqBody::Bytes(body.into());
        self
    }

    pub fn stream_body(mut self, body: ReqBody) -> Self {
        self.body = body;
        self
    }

    pub fn json<T: Serialize>(mut self, value: &T) -> Self {
        match serde_json::to_vec(value) {
            Ok(bytes) => {
                self.headers
                    .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
                self.body(bytes)
            }
            Err(e) => {
                self.url = Err(Error::Encode(e.to_string()));
                self
            }
        }
    }

    pub async fn send(self) -> Result<Response> {
        self.client.clone().execute(self).await
    }
}
