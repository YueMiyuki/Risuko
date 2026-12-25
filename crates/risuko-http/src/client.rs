use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::header::{
    HeaderMap, HeaderValue, ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH, COOKIE,
    PROXY_AUTHORIZATION, SET_COOKIE, TRANSFER_ENCODING,
};
use http::{Method, Request, Uri};
use http_body_util::combinators::BoxBody;
use http_body_util::BodyExt;
use hyper_util::client::legacy::Client as HyperClient;
use url::Url;

use crate::body::ReqBody;
use crate::builder::ClientBuilder;
use crate::connector::Connector;
use crate::cookies::Jar;
use crate::decompress::{self, Encoding};
use crate::dial::Dialer;
use crate::error::{Error, Result};
use crate::into_url::IntoUrl;
use crate::redirect::{self, Policy};
use crate::request::RequestBuilder;
use crate::response::Response;

// A redirect body is read only so the connection can be used again
const DRAIN_LIMIT: Duration = Duration::from_secs(1);

#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

pub(crate) struct Inner {
    pub(crate) hyper: HyperClient<Connector, BoxBody<Bytes, Error>>,
    pub(crate) dialer: Dialer,
    pub(crate) default_headers: HeaderMap,
    pub(crate) redirect: Policy,
    pub(crate) timeout: Option<Duration>,
    pub(crate) gzip: bool,
    pub(crate) deflate: bool,
    pub(crate) accept_encoding: Option<HeaderValue>,
    pub(crate) cookie_jar: Option<Arc<Jar>>,
}

impl Client {
    pub(crate) fn new(inner: Inner) -> Self {
        Self {
            inner: Arc::new(inner),
        }
    }

    pub fn builder() -> ClientBuilder {
        ClientBuilder::new()
    }

    pub fn get<U: IntoUrl>(&self, url: U) -> RequestBuilder {
        self.request(Method::GET, url)
    }

    pub fn post<U: IntoUrl>(&self, url: U) -> RequestBuilder {
        self.request(Method::POST, url)
    }

    pub fn put<U: IntoUrl>(&self, url: U) -> RequestBuilder {
        self.request(Method::PUT, url)
    }

    pub fn delete<U: IntoUrl>(&self, url: U) -> RequestBuilder {
        self.request(Method::DELETE, url)
    }

    pub fn request<U: IntoUrl>(&self, method: Method, url: U) -> RequestBuilder {
        RequestBuilder::new(self.clone(), method, url.into_url())
    }

    pub fn jar_cookies(&self, url: &Url) -> Option<HeaderValue> {
        self.inner.cookie_jar.as_ref()?.cookies(url)
    }

    pub(crate) async fn execute(&self, request: RequestBuilder) -> Result<Response> {
        let url = request.url?;
        let mut headers = self.inner.default_headers.clone();
        headers.extend(request.headers);
        let deadline = request
            .timeout
            .or(self.inner.timeout)
            .and_then(|limit| tokio::time::Instant::now().checked_add(limit));
        let sending = self.follow(request.method, url, headers, request.body);
        let mut response = match deadline {
            Some(deadline) => tokio::time::timeout_at(deadline, sending)
                .await
                .map_err(|_| Error::Timeout)??,
            None => sending.await?,
        };
        response.set_deadline(deadline);
        Ok(response)
    }

    async fn follow(
        &self,
        mut method: Method,
        mut url: Url,
        mut headers: HeaderMap,
        mut body: ReqBody,
    ) -> Result<Response> {
        let mut redirects = 0;
        loop {
            let response = self
                .send_once(&method, &url, &headers, body.clone())
                .await?;
            let policy = &self.inner.redirect;
            let Some(next) = policy.next(&response, &url, redirects)? else {
                return Ok(response);
            };
            redirects += 1;
            redirect::rewrite(
                response.status(),
                &url,
                &next,
                &mut method,
                &mut headers,
                &mut body,
            );
            let _ = tokio::time::timeout(DRAIN_LIMIT, response.drain_bounded()).await;
            url = next;
        }
    }

    async fn send_once(
        &self,
        method: &Method,
        url: &Url,
        headers: &HeaderMap,
        body: ReqBody,
    ) -> Result<Response> {
        let mut headers = headers.clone();
        self.complete_headers(&mut headers, url, &body);
        let mut request = Request::new(body.into_hyper_body());
        *request.method_mut() = method.clone();
        *request.uri_mut() = request_uri(url)?;
        *request.headers_mut() = headers;

        let (parts, body) = self.inner.hyper.request(request).await?.into_parts();
        if let Some(jar) = &self.inner.cookie_jar {
            jar.set_cookies(&mut parts.headers.get_all(SET_COOKIE).iter(), url);
        }

        let mut headers = parts.headers;
        let encoding = headers
            .get(CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok())
            .and_then(Encoding::from_header)
            .filter(|encoding| match encoding {
                Encoding::Gzip => self.inner.gzip,
                Encoding::Deflate => self.inner.deflate,
            });
        let body = body.map_err(Error::from).boxed();
        let body = match encoding {
            Some(encoding) => {
                headers.remove(CONTENT_LENGTH);
                headers.remove(CONTENT_ENCODING);
                decompress::decode(body, encoding)
            }
            None => body,
        };
        Ok(Response::new(parts.status, headers, url.clone(), body))
    }

    fn complete_headers(&self, headers: &mut HeaderMap, url: &Url, body: &ReqBody) {
        let dialer = &self.inner.dialer;
        let forward = url.host_str().and_then(|host| {
            let port = url.port_or_known_default()?;
            dialer.forwarding_proxy(host, port, url.scheme() == "https")
        });
        if let Some(auth) = forward
            .and_then(|proxy| proxy.http_basic_authorization())
            .and_then(|auth| HeaderValue::from_str(&auth).ok())
        {
            headers.entry(PROXY_AUTHORIZATION).or_insert(auth);
        }
        if let Some(accept) = &self.inner.accept_encoding {
            headers.entry(ACCEPT_ENCODING).or_insert(accept.clone());
        }
        if let Some(cookie) = self
            .jar_cookies(url)
            .filter(|_| !headers.contains_key(COOKIE))
        {
            headers.insert(COOKIE, cookie);
        }
        if let ReqBody::File(file) = body {
            if let Some(length) = file.content_length() {
                if !headers.contains_key(TRANSFER_ENCODING) {
                    headers.entry(CONTENT_LENGTH).or_insert(length.into());
                }
            }
        }
    }
}

// Credentials in the address never go on the request line, which a proxy would see
fn request_uri(url: &Url) -> Result<Uri> {
    let mut url = url.clone();
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.as_str()
        .parse()
        .map_err(|e: http::uri::InvalidUri| Error::Url(e.to_string()))
}

#[cfg(test)]
mod tests;
